use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    sync::LazyLock,
    time::{Duration, Instant},
};

pub const GAME: &str = "wow-forever";
pub const REVISION: &str = "forever-lexicon-v2";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Zone,
    Quest,
    Npc,
    Monster,
    Instance,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Evidence {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub hint: String,
    pub source: String,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(flatten)]
    evidence: Evidence,
    aliases: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Observation {
    pub game: String,
    pub minimap: String,
    pub tracker: String,
    pub target: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Recognition {
    pub revision: String,
    pub matches: Vec<Evidence>,
}

static ENTRIES: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/forever.json")).expect("valid embedded game pack")
});

fn normalize(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|value| value.is_alphanumeric())
        .collect()
}

impl Observation {
    pub fn valid(&self) -> bool {
        self.game == GAME
            && [&self.minimap, &self.tracker, &self.target]
                .iter()
                .all(|text| text.len() <= 8192)
    }
}

pub fn recognize(observation: &Observation) -> Recognition {
    let minimap = normalize(&observation.minimap);
    let tracker = normalize(&observation.tracker);
    let target = normalize(&observation.target);
    let matches = ENTRIES
        .iter()
        .filter_map(|entry| {
            let region = match entry.evidence.kind {
                Kind::Zone | Kind::Instance => &minimap,
                Kind::Quest => &tracker,
                Kind::Npc | Kind::Monster => &target,
            };
            std::iter::once(&entry.evidence.name)
                .chain(&entry.aliases)
                .any(|alias| region.contains(&normalize(alias)))
                .then(|| entry.evidence.clone())
        })
        .collect();
    Recognition {
        revision: REVISION.into(),
        matches,
    }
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
