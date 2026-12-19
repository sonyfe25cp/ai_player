//! An immutable, text-only snapshot. The model never receives a scope or a
//! database handle. Evidence ids are local to this bounded window.
use anyhow::{Result, ensure};
use azeroth_companion::memory::{Insight, Notebook, eligible_turn, explicit_goal_turn};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const MAX_PAYLOAD: usize = 4400; // Leave space for Pi's policy within the 6000-byte limit.
pub(super) const WINDOW: usize = 6;

#[derive(Clone, Serialize)]
pub(super) struct Exchange {
    pub id: u64,
    pub user: String,
    assistant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    invitation: Option<&'static str>,
    #[serde(skip)]
    goal_statement: bool,
}

fn excerpt(text: &str, limit: usize) -> String {
    let mut s = String::new();
    for c in text.trim().chars().filter(|c| !c.is_control()) {
        if s.len() + c.len_utf8() > limit {
            break;
        }
        s.push(c);
    }
    s
}

// Punctuation inserted by speech recognition must not count as a second
// independent statement of preference.
pub(super) fn distinctive(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl Exchange {
    pub fn new(id: u64, question: &str, answer: &str) -> Option<Self> {
        if !eligible_turn(question, answer) || question.trim().starts_with("【溪灯事件】") {
            return None;
        }
        let user = excerpt(question, 288);
        let assistant = excerpt(answer, 120);
        if distinctive(&user).is_empty() || assistant.is_empty() {
            return None;
        }
        Some(Self {
            id,
            user,
            assistant,
            invitation: None,
            goal_statement: explicit_goal_turn(question),
        })
    }
}

#[derive(Serialize)]
pub(super) struct Batch {
    pub turns: Vec<Exchange>,
    known: Vec<Insight>,
    facts: Vec<String>,
    #[serde(skip)]
    previous: u64,
}

pub(super) struct Update {
    pub changes: Vec<Insight>,
    pub redirects: Vec<String>,
    pub engaged: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    changes: Vec<Proposal>,
    #[serde(default)]
    engaged: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    kind: String,
    key: String,
    text: String,
    anchor: String,
    evidence: Vec<u64>,
}

impl Batch {
    pub fn new(turns: Vec<Exchange>, previous: u64, book: Notebook) -> Self {
        let mut known = book.insights();
        known.sort_by_key(|i| i.kind != "goal");
        let mut facts = book.explicit_facts();
        facts.sort_by_key(|s| !s.starts_with("计划=") && !s.starts_with("长期目标="));
        let mut batch = Self {
            turns,
            known: vec![],
            facts: vec![],
            previous,
        };
        // The cap includes JSON escaping. Preserve the newest evidence even
        // when the previous notes are long or text is mostly punctuation.
        while batch.turns.len() > 2 && batch.bytes() > 3000 {
            batch.turns.remove(0);
        }
        for fact in facts.into_iter().take(8) {
            batch.facts.push(excerpt(&fact, 144));
            if batch.bytes() > MAX_PAYLOAD - 650 {
                batch.facts.pop();
                break;
            }
        }
        for item in known.into_iter().take(8) {
            batch.known.push(item);
            if batch.bytes() > MAX_PAYLOAD {
                batch.known.pop();
                break;
            }
        }
        batch
    }

    fn bytes(&self) -> usize {
        serde_json::to_vec(self)
            .expect("text-only reflection batch")
            .len()
    }

    // Lower priority than dialogue and goals. A full batch simply skips
    // feedback review, with no additional request or change to its schedule.
    pub fn attach_review(&mut self, review: Option<(u64, &'static str)>) {
        if let Some((id, topic)) = review
            && id > self.previous
            && let Some(index) = self.turns.iter().position(|t| t.id == id)
        {
            self.turns[index].invitation = Some(topic);
            if self.bytes() > MAX_PAYLOAD {
                self.turns[index].invitation = None;
            }
        }
    }

    pub fn encode(&self) -> Result<String> {
        let payload = serde_json::to_string(self)?;
        ensure!((2..=WINDOW).contains(&self.turns.len()) && payload.len() <= MAX_PAYLOAD);
        Ok(payload)
    }

    pub fn validate(&self, response: &str) -> Result<Update> {
        ensure!(response.len() <= 8192);
        let delta: Delta = serde_json::from_str(response.trim())?;
        ensure!(delta.changes.len() <= 3);
        if let Some(id) = delta.engaged {
            ensure!(
                id > self.previous
                    && self
                        .turns
                        .iter()
                        .any(|t| t.id == id && t.invitation.is_some())
            );
        }
        let mut slots = BTreeSet::new();
        let mut changes = Vec::new();
        let mut redirects = Vec::new();
        let last_goal = self
            .turns
            .iter()
            .rev()
            .find(|t| t.goal_statement)
            .map_or(0, |t| t.id);
        for p in delta.changes {
            let mut ids = BTreeSet::new();
            let mut users = BTreeSet::new();
            for &id in &p.evidence {
                let Some(turn) = self.turns.iter().find(|t| t.id == id) else {
                    anyhow::bail!("证据轮次无效");
                };
                ensure!(ids.insert(id));
                users.insert(distinctive(&turn.user));
            }
            ensure!(matches!(p.kind.as_str(), "goal" | "preference" | "thread"));
            ensure!(slots.insert((p.kind.clone(), p.key.clone())));
            ensure!((2..=16).contains(&p.key.chars().count()));
            ensure!(p.text.chars().count() <= 48 && p.anchor.chars().count() <= 16);
            for s in [&p.key, &p.text, &p.anchor] {
                ensure!(s.trim() == s && !s.contains(char::is_control));
                ensure!(s.is_empty() || eligible_turn(s, "确认"));
            }
            let existing = self
                .known
                .iter()
                .find(|i| i.kind == p.kind && i.key == p.key);
            let goal = p.kind == "goal"
                && self
                    .facts
                    .iter()
                    .any(|f| f.split_once('=').is_some_and(|(key, _)| key == p.key));
            // No change may be based solely on overlapping turns from the last
            // batch. One weak guess must not become stronger on each replay.
            if ids.iter().all(|&id| id <= self.previous)
                || (p.kind == "goal" && ids.iter().all(|&id| id <= last_goal))
                || (goal && self.facts.contains(&format!("{}={}", p.key, p.text)))
                || (p.text.is_empty() && existing.is_none() && !goal)
                || (!p.text.is_empty()
                    && p.kind != "thread"
                    && users.len() < 2
                    && !(p.kind == "goal" && (existing.is_some() || goal)))
                || existing.is_some_and(|i| i.text == p.text && i.anchor == p.anchor)
            {
                continue;
            }
            if goal {
                redirects.push(p.key.clone());
            }
            changes.push(Insight {
                kind: p.kind,
                key: p.key,
                text: p.text,
                anchor: p.anchor,
            });
        }
        Ok(Update {
            changes,
            redirects,
            engaged: delta.engaged,
        })
    }
}
