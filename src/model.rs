use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub const GAME: &str = "wow-forever";
pub const REVISION: &str = "forever-71542-v4";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Zone,
    Quest,
    Npc,
    Monster,
    Instance,
    /// Searchable concepts such as professions or mechanics, never OCR targets.
    Topic,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Evidence {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub hint: String,
    pub source: String,
}

/// Only these fields belong in an observation sent to a conversational model.
/// The full hint and its source are available separately via knowledge::search.
#[derive(Debug, Serialize)]
pub struct Entity<'a> {
    pub id: &'a str,
    pub kind: Kind,
    pub name: &'a str,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Observation {
    pub game: String,
    pub minimap: String,
    pub tracker: String,
    pub target: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Recognition {
    pub revision: String,
    pub matches: Vec<Evidence>,
}

impl Recognition {
    pub fn entities(&self) -> Vec<Entity<'_>> {
        self.matches
            .iter()
            .map(|item| Entity {
                id: &item.id,
                kind: item.kind,
                name: &item.name,
            })
            .collect()
    }
}

impl Observation {
    pub(crate) fn bounded(&self) -> bool {
        self.game.len() <= 64
            && [&self.minimap, &self.tracker, &self.target]
                .iter()
                .all(|text| text.len() <= 8192)
    }

    pub fn valid(&self) -> bool {
        self.bounded() && crate::knowledge::supports(&self.game)
    }
}

pub fn recognize(observation: &Observation) -> Recognition {
    crate::knowledge::recognize(observation)
}

#[derive(Default)]
pub struct StoryGate {
    candidate: Option<(String, Instant)>,
    spoken: HashSet<String>,
    last: Option<Instant>,
}

impl StoryGate {
    pub fn observe<'answer>(
        &mut self,
        result: &'answer Recognition,
        now: Instant,
    ) -> Option<&'answer Evidence> {
        let mut places = result
            .matches
            .iter()
            .filter(|item| matches!(item.kind, Kind::Zone | Kind::Instance));
        let place = places.next().filter(|_| places.next().is_none());
        let Some(place) = place else {
            self.candidate = None;
            return None;
        };
        let (name, since) = self
            .candidate
            .get_or_insert_with(|| (place.id.clone(), now));
        if *name != place.id {
            self.candidate = Some((place.id.clone(), now));
            return None;
        }
        if now.duration_since(*since) < Duration::from_secs(2)
            || self
                .last
                .is_some_and(|last| now.duration_since(last) < Duration::from_secs(90))
            || self.spoken.contains(&place.id)
        {
            return None;
        }
        self.last = Some(now);
        self.spoken.insert(place.id.clone());
        Some(place)
    }

    pub fn reset_candidate(&mut self) {
        self.candidate = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(minimap: &str) -> Recognition {
        recognize(&Observation {
            game: GAME.into(),
            minimap: minimap.into(),
            tracker: "剿 灭 狗 头 人 0/10".into(),
            target: "Marshal McBride".into(),
        })
    }

    #[test]
    fn recognizes_only_in_expected_regions() {
        let result = sample("Elwynn Forest 剿灭狗头人");
        assert_eq!(
            result
                .matches
                .iter()
                .map(|item| item.kind)
                .collect::<Vec<_>>(),
            [Kind::Zone, Kind::Quest, Kind::Npc]
        );
        assert_eq!(sample("剿灭狗头人").matches.len(), 2);
    }

    #[test]
    fn story_requires_stability_and_avoids_repetition() {
        let now = Instant::now();
        let mut gate = StoryGate::default();
        let goldshire = sample("闪金镇");
        let westfall = sample("Westfall");
        assert!(gate.observe(&goldshire, now).is_none());
        assert!(
            gate.observe(&goldshire, now + Duration::from_secs(2))
                .is_some()
        );
        assert!(
            gate.observe(&westfall, now + Duration::from_secs(3))
                .is_none()
        );
        assert!(
            gate.observe(&westfall, now + Duration::from_secs(6))
                .is_none()
        );
        assert!(
            gate.observe(&westfall, now + Duration::from_secs(92))
                .is_some()
        );
        assert!(
            gate.observe(&westfall, now + Duration::from_secs(200))
                .is_none()
        );
    }

    #[test]
    fn ambiguous_places_reset_stability() {
        let now = Instant::now();
        let mut gate = StoryGate::default();
        assert!(gate.observe(&sample("闪金镇"), now).is_none());
        assert!(
            gate.observe(&sample("闪金镇 艾尔文森林"), now + Duration::from_secs(2))
                .is_none()
        );
        assert!(
            gate.observe(&sample("闪金镇"), now + Duration::from_secs(4))
                .is_none()
        );
    }
}
