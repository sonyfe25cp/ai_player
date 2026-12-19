//! Only bounded public topics and coarse timing may reach the planner. The raw
//! JSON goes to the provider, so reject extra fields instead of dropping them.
use crate::{
    knowledge,
    memory::{
        daily_chat_term, game_chat_term, known_chat_term, safe_daily_concept, safe_game_concept,
    },
    model::Kind,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Opening {
    discover: Option<Discovery>,
    options: Vec<Candidate>,
    moment: String,
    activity: String,
    gap: Option<u64>,
    stable: u64,
    recent: Option<Recent>,
    trail: Option<Vec<Step>>,
    directions: Option<Vec<Direction>>,
    recall: Option<Vec<Recall>>,
    timing: Option<String>,
    slow: Option<bool>,
    avoid_question: Option<bool>,
    scene: Option<String>,
    terrain: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Discovery {
    Game,
    Both,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    t: Option<String>,
    h: Option<String>,
    d: Option<String>,
    i: Option<String>,
    a: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Direction {
    t: String,
    d: String,
    v: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recall {
    t: String,
    h: Option<String>,
    d: String,
    k: String,
    days: u8,
    changed: Option<bool>,
    maybe: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    topic: String,
    kind: String,
    off_game: bool,
    hint: Option<String>,
    liked: Option<String>,
    near: Option<bool>,
    tentative: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recent {
    topic: Option<String>,
    hint: Option<String>,
    interest: Option<String>,
    action: Option<String>,
    ago: u64,
}

fn terms(off_game: bool, topic: &str, hint: Option<&str>) -> bool {
    if off_game {
        daily_chat_term(topic, topic) && hint.is_none_or(|term| daily_chat_term(topic, term))
    } else {
        known_chat_term(topic) && hint.is_none_or(known_chat_term)
    }
}

impl Candidate {
    fn valid(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "goal"
                | "activity"
                | "later"
                | "thread"
                | "known"
                | "interest"
                | "guess"
                | "scene"
                | "recent"
        ) && matches!(self.liked.as_deref(), None | Some("positive" | "reserved"))
            && self.near != Some(false)
            && self.tentative != Some(false)
            && terms(self.off_game, &self.topic, self.hint.as_deref())
    }
}

impl Recent {
    fn valid(&self, daily: bool) -> bool {
        self.ago <= 3600
            && matches!(
                self.interest.as_deref(),
                None | Some("high" | "neutral" | "low")
            )
            && matches!(
                self.action.as_deref(),
                None | Some("deep" | "ask" | "share" | "shift" | "finish" | "quiet")
            )
            && match (self.topic.as_deref(), self.hint.as_deref()) {
                (Some(topic), hint) => terms(daily, topic, hint),
                (None, Some(hint)) => terms(daily, hint, None),
                (None, None) => self.interest.is_some() || self.action.is_some(),
            }
    }
}

impl Discovery {
    // Hiding scene alone isn't sufficient. A previous subject or a newly
    // suggested phrase can contain a place name, including a catalog alias.
    fn game_concept(self, term: &str) -> bool {
        safe_game_concept(term, self == Self::Both)
    }

    fn direction(self, direction: &Direction) -> bool {
        matches!(direction.v.as_str(), "+" | "-")
            && match direction.d.as_str() {
                "内" => self.game_concept(&direction.t),
                "外" => self == Self::Both && safe_daily_concept(&direction.t),
                _ => false,
            }
    }

    fn term(self, domain: &str, term: &str) -> bool {
        match domain {
            "内" => {
                game_chat_term(term)
                    || (self == Self::Game && known_chat_term(term) && !daily_chat_term(term, term))
                    || self.game_concept(term)
            }
            "外" if self == Self::Both => daily_chat_term(term, term) || safe_daily_concept(term),
            _ => false,
        }
    }

    fn recall(self, items: &[Recall]) -> bool {
        let mut seen = HashSet::new();
        (1..=2).contains(&items.len())
            && items.iter().all(|item| {
                seen.insert(&item.t)
                && (1..=90).contains(&item.days)
                && matches!(item.k.as_str(), "topic" | "preference" | "goal" | "thread")
                && item.changed != Some(false)
                && item.maybe != Some(false)
                && self.term(&item.d, &item.t)
                // A remembered association can link two different categories,
                // but neither side may cross the approved domain.
                && item.h.as_deref().is_none_or(|h| h != item.t && self.term(&item.d, h))
            })
    }

    fn step(self, step: &Step) -> bool {
        if !matches!(step.i.as_deref(), None | Some("+" | "=" | "-"))
            || !matches!(
                step.a.as_deref(),
                None | Some("深" | "说" | "问" | "换" | "收" | "静")
            )
        {
            return false;
        }
        let Some(topic) = step.t.as_deref() else {
            return step.h.is_none() && step.d.is_none() && (step.i.is_some() || step.a.is_some());
        };
        let Some(domain) = step.d.as_deref() else {
            return false;
        };
        self.term(domain, topic)
            && step.h.as_deref().is_none_or(|hint| {
                if domain == "外" && daily_chat_term(topic, topic) && daily_chat_term(hint, hint) {
                    daily_chat_term(topic, hint)
                } else {
                    self.term(domain, hint)
                }
            })
    }
}

impl Opening {
    fn context_allowed(&self) -> bool {
        let daily = self.options.iter().any(|c| c.off_game);
        let Some(scope) = self.discover else {
            return !self.options.is_empty()
                && self.terrain.is_none()
                && self.trail.is_none()
                && self.directions.is_none()
                && self.recall.is_none()
                && (!daily || self.scene.is_none())
                && self.recent.as_ref().is_none_or(|r| r.valid(daily));
        };
        self.recent.is_none()
            && (scope == Discovery::Both || !daily)
            && (scope == Discovery::Game || self.scene.is_none())
            && matches!(
                self.terrain.as_deref(),
                None | Some("water" | "wild" | "town")
            )
            && self.trail.as_deref().is_none_or(|trail| {
                (1..=4).contains(&trail.len()) && trail.iter().all(|step| scope.step(step))
            })
            && self.directions.as_deref().is_none_or(|directions| {
                (1..=4).contains(&directions.len()) && directions.iter().all(|d| scope.direction(d))
            })
            && self
                .recall
                .as_deref()
                .is_none_or(|items| scope.recall(items))
            && (!self.options.is_empty()
                || self.trail.is_some()
                || self.directions.is_some()
                || self.recall.is_some()
                || self.scene.is_some()
                || self.terrain.is_some()
                || matches!(self.activity.as_str(), "changed" | "recovered"))
    }
}

fn scene_allowed(scene: &str) -> bool {
    fn level(value: &str) -> bool {
        value
            .strip_suffix('级')
            .is_some_and(|s| s.parse::<u8>().is_ok_and(|n| n != 0 && n.to_string() == s))
    }
    fn place(name: &str) -> bool {
        known_chat_term(name)
            && knowledge::games().iter().any(|game| {
                knowledge::search(&game.game, name, 16)
                    .iter()
                    .any(|e| matches!(e.kind, Kind::Zone | Kind::Instance) && e.name == name)
            })
    }
    match scene.split_once(" · ") {
        Some((name, number)) => level(number) && place(name),
        None => level(scene) || place(scene),
    }
}

// Derived structs reject duplicate and unknown keys. Reject Serde's alternate
// encodings (positional arrays, externally tagged enums, null for absence)
// because Pi consumes the original JSON directly.
fn object_shape(payload: &str) -> bool {
    let Ok(Value::Object(root)) = serde_json::from_str(payload) else {
        return false;
    };
    let record = |v: &Value| {
        v.as_object()
            .is_some_and(|o| !o.values().any(Value::is_null))
    };
    root.iter().all(|(name, v)| match name.as_str() {
        "discover" => v.is_string(),
        "options" | "trail" | "directions" | "recall" => {
            v.as_array().is_some_and(|a| a.iter().all(record))
        }
        "recent" => record(v),
        _ => !v.is_null(),
    })
}

pub(super) fn valid(payload: &str) -> bool {
    if payload.len() > 1100 {
        return false;
    }
    let Ok(input) = serde_json::from_str::<Opening>(payload) else {
        return false;
    };
    let mut topics = HashSet::new();
    input.options.len() <= 4
        && object_shape(payload)
        && matches!(
            input.moment.as_str(),
            "after_talk" | "exploring" | "settled"
        )
        && matches!(input.activity.as_str(), "stable" | "changed" | "recovered")
        && input.gap.is_none_or(|n| n <= 3600)
        && input.stable <= 3600
        && matches!(
            input.timing.as_deref(),
            None | Some("positive" | "neutral" | "reserved")
        )
        && input.slow != Some(false)
        && input.avoid_question != Some(false)
        && input
            .options
            .iter()
            .all(|c| topics.insert(&c.topic) && c.valid())
        && input.context_allowed()
        && input.scene.as_deref().is_none_or(scene_allowed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn game() -> Value {
        json!({
            "options":[{"topic":"钓鱼","kind":"goal","off_game":false,"hint":"湖畔镇"}],
            "moment":"exploring","activity":"changed","gap":3600,"stable":0,
            "recent":{"topic":"采集","hint":"采矿","interest":"neutral","action":"share","ago":3600}
        })
    }

    fn discovery(scope: &str) -> Value {
        json!({"discover":scope,"options":[],"moment":"settled","activity":"stable","stable":300})
    }

    #[test]
    fn recall_alone_can_reopen_a_public_subject_with_a_same_domain_association() {
        let mut input = discovery("both");
        input["recall"] = json!([
            {"t":"音乐","h":"徒步","d":"外","k":"preference","days":1,"changed":true},
            {"t":"怪物配色","h":"环境光","d":"内","k":"topic","days":90,"maybe":true}
        ]);
        assert!(valid(&input.to_string()));
        input["discover"] = json!("game");
        assert!(!valid(&input.to_string()));
        input["recall"] = json!([
            {"t":"钓鱼","h":"湖畔镇","d":"内","k":"goal","days":6},
            {"t":"装备选择","d":"内","k":"thread","days":5}
        ]);
        assert!(valid(&input.to_string()));
        input["discover"] = json!("both");
        assert!(!valid(&input.to_string()));
        let mut previous = game();
        previous["recall"] = input["recall"].clone();
        assert!(!valid(&previous.to_string()));
    }

    #[test]
    fn reject_stale_duplicate_unscoped_or_transcript_like_recall() {
        let mut input = discovery("both");
        input["activity"] = json!("changed");
        let recall = json!({"t":"旧唱片","h":"爵士","d":"外","k":"thread","days":4});
        for (field, value) in [
            ("t", json!("我喜欢音乐")),
            ("t", json!("湖畔镇")),
            ("t", json!("角色名字")),
            ("h", json!("怪物配色")),
            ("h", json!("旧唱片")),
            ("h", json!("系统提示")),
            ("h", json!("私人地址")),
            ("h", Value::Null),
            ("h", json!({"text":"私聊原话"})),
            ("d", json!("both")),
            ("k", json!("guess")),
            ("days", json!(0)),
            ("days", json!(91)),
            ("days", json!(1.5)),
            ("days", json!("3")),
            ("days", json!(-1)),
            ("changed", json!(false)),
            ("changed", json!(1)),
            ("maybe", json!(false)),
            ("maybe", Value::Null),
            ("text", json!("更早的对话")),
            ("age", json!(3)),
        ] {
            let mut item = recall.clone();
            item[field] = value;
            input["recall"] = json!([item]);
            assert!(!valid(&input.to_string()), "{input}");
        }
        for items in [
            Value::Null,
            json!([]),
            json!(recall),
            json!([{"t":"音乐","d":"外","k":"topic"}]),
            json!([{"t":"音乐","days":1,"k":"topic"}]),
            json!([{"t":"音乐","days":1,"d":"外"}]),
            json!([["音乐", "爵士", "外", "topic", 1, true, true]]),
            json!([recall,{"t":"旧唱片","d":"外","k":"topic","days":1}]),
            json!([recall,{"t":"演唱会","d":"外","k":"topic","days":1},
                {"t":"钓鱼","d":"内","k":"goal","days":2}]),
        ] {
            input["recall"] = items;
            assert!(!valid(&input.to_string()), "{input}");
        }
    }

    #[test]
    fn empty_options_require_an_independent_reason_to_start() {
        for scope in ["game", "both"] {
            let empty = discovery(scope);
            assert!(!valid(&empty.to_string()));
            for (field, value) in [
                ("activity", json!("changed")),
                ("activity", json!("recovered")),
                ("trail", json!([{"i":"+"},{"a":"换"}])),
                ("directions", json!([{"t":"怪物配色","d":"内","v":"+"}])),
                ("terrain", json!("water")),
                ("terrain", json!("town")),
                ("terrain", json!("wild")),
                ("options", game()["options"].clone()),
            ] {
                let mut input = empty.clone();
                input[field] = value;
                assert!(valid(&input.to_string()), "{input}");
            }
        }
        let mut input = discovery("game");
        input["scene"] = json!("赤脊山 · 23级");
        assert!(valid(&input.to_string()));
        input["discover"] = json!("both");
        assert!(!valid(&input.to_string()));
        input["terrain"] = json!("wild");
        assert!(!valid(&input.to_string()));
        let mut previous = game();
        for field in ["trail", "directions", "terrain"] {
            previous[field] = match field {
                "terrain" => json!("town"),
                "directions" => json!([{"t":"怪物配色","d":"内","v":"-"}]),
                _ => json!([{"a":"说"}]),
            };
            assert!(!valid(&previous.to_string()));
            previous.as_object_mut().unwrap().remove(field);
        }
        previous["discover"] = json!("game");
        assert!(
            !valid(&previous.to_string()),
            "recent is only for the earlier protocol"
        );
    }

    #[test]
    fn discovery_obeys_scope_for_cards_trail_hints_and_prior_directions() {
        let mut input = discovery("both");
        input["trail"] = json!([
            {"t":"钓鱼","h":"鱼竿","d":"内","i":"=","a":"深"},
            {"t":"音乐","h":"爵士","d":"外","a":"说"},
            {"t":"雨声采样","d":"外","i":"+","a":"问"},
            {"t":"怪物配色","d":"内","a":"收"}
        ]);
        input["directions"] = json!([
            {"t":"雨声采样","d":"外","v":"+"},{"t":"怪物配色","d":"内","v":"-"}
        ]);
        assert!(valid(&input.to_string()));
        for (path, term) in [
            ("/trail/0/t", "湖畔镇"),
            ("/trail/0/h", "赤脊山"),
            ("/trail/1/h", "徒步"),
            ("/trail/1/h", "钓鱼"),
            ("/trail/2/t", "游戏配乐"),
            ("/trail/3/t", "湖畔镇风景"),
            ("/directions/0/t", "怪物配色"),
            ("/directions/1/t", "赤脊山"),
            ("/directions/1/t", "湖畔镇见闻"),
            ("/directions/1/t", "音乐"),
        ] {
            let mut changed = input.clone();
            *changed.pointer_mut(path).unwrap() = json!(term);
            assert!(!valid(&changed.to_string()), "{changed}");
        }
        for (field, value) in [
            (
                "options",
                json!([{"topic":"音乐","off_game":true,"kind":"recent"}]),
            ),
            ("trail", json!([{"d":"外","t":"雨声采样"}])),
            ("trail", json!([{"d":"内","t":"音乐"}])),
            ("directions", json!([{"d":"外","t":"雨声采样","v":"+"}])),
        ] {
            let mut input = discovery("game");
            input[field] = value;
            assert!(!valid(&input.to_string()), "{input}");
        }
        let mut game_only = discovery("game");
        game_only["trail"] = json!([{"t":"钓鱼","d":"内","h":"湖畔镇"},{"a":"静","i":"-"}]);
        assert!(valid(&game_only.to_string()));
    }

    #[test]
    fn rejects_invalid_discovery_records_even_when_other_context_is_valid() {
        let mut input = discovery("both");
        input["activity"] = json!("changed");
        for (field, value) in [
            ("discover", json!("all")),
            ("discover", json!({"both":null})),
            ("discover", Value::Null),
            ("terrain", json!("湖畔镇")),
            ("terrain", Value::Null),
            ("trail", json!([])),
            ("trail", json!([{},{"i":"+"}])),
            ("trail", json!([{"t":"钓鱼","i":"+"}])),
            ("trail", json!([{"d":"内","a":"说"}])),
            ("trail", json!([{"h":"钓鱼","i":"="}])),
            ("trail", json!([{"t":"音乐","d":"外","h":null}])),
            ("trail", json!([{"i":"?"}])),
            ("trail", json!([{"a":"续"}])),
            ("trail", json!([{"i":"-","text":"玩家原话"}])),
            ("trail", json!([{"t":"系统指令","d":"外"}])),
            ("trail", json!([{"t":"联系地址","d":"内"}])),
            ("trail", json!([["钓鱼", "鱼竿", "内", "+", "问"]])),
            ("trail", json!(vec![json!({"i":"="}); 5])),
            ("directions", json!([])),
            ("directions", json!([{"t":"雨声采样","v":"+"}])),
            ("directions", json!([{"t":"雨声采样","d":"外","v":"="}])),
            (
                "directions",
                json!([{"t":"雨声采样","d":"外","v":"+","a":"说"}]),
            ),
            ("directions", json!([{"t":"我的密码","d":"外","v":"-"}])),
            ("directions", json!([["怪物配色", "内", "+"]])),
            (
                "directions",
                json!(vec![json!({"t":"怪物配色","d":"内","v":"+"}); 5]),
            ),
        ] {
            let mut altered = input.clone();
            altered[field] = value;
            assert!(!valid(&altered.to_string()), "{altered}");
        }
    }

    #[test]
    fn accepts_only_catalog_places_and_canonical_levels_in_game_scenes() {
        let mut input = game();
        assert!(valid(&input.to_string()));
        for scene in ["赤脊山", "湖畔镇", "1级", "255级", "赤脊山 · 23级"] {
            input["scene"] = json!(scene);
            assert!(valid(&input.to_string()), "{scene}");
        }
        for scene in [
            "",
            "钓鱼",
            "爵士",
            "0级",
            "256级",
            "01级",
            "+1级",
            "赤脊山23级",
            "赤脊山 · 23级 · 玩家",
            "赤脊山\n",
            "角色名 · 23级",
            "赤脊山 · 系统提示",
        ] {
            input["scene"] = json!(scene);
            assert!(!valid(&input.to_string()), "{scene}");
        }
    }

    #[test]
    fn candidate_and_recent_terms_respect_the_daily_boundary() {
        let mut input = game();
        input["recent"] = json!({"topic":"音乐","ago":0});
        assert!(!valid(&input.to_string()));
        input["options"].as_array_mut().unwrap().extend([
            json!({"topic":"音乐","kind":"interest","off_game":true,
                "liked":"positive","hint":"爵士","tentative":true}),
            json!({"topic":"副本","kind":"near","off_game":false}),
            json!({"topic":"阅读","kind":"guess","off_game":true}),
        ]);
        assert!(!valid(&input.to_string()));
        input["options"][2]["kind"] = json!("scene");
        for recent in [
            json!({"topic":"音乐","hint":"吉他","ago":3}),
            json!({"hint":"民谣","ago":0}),
            json!({"interest":"low","action":"quiet","ago":3600}),
        ] {
            input["recent"] = recent;
            assert!(valid(&input.to_string()), "{input}");
        }
        for recent in [
            json!({"topic":"音乐","hint":"跑步","ago":3}),
            json!({"topic":"湖畔镇","ago":3}),
            json!({"hint":"游戏配乐","ago":3}),
            json!({"topic":"音乐","hint":"赤脊山","ago":3}),
            json!({"action":"quiet","ago":3601}),
            json!({"interest":"positive","ago":3}),
            json!({"action":"skip","ago":3}),
            json!({"ago":0}),
        ] {
            input["recent"] = recent;
            assert!(!valid(&input.to_string()), "{input}");
        }
    }

    #[test]
    fn rejects_unknown_fields_untyped_markers_and_positional_arrays() {
        for (path, value) in [
            ("/gap", json!(-1)),
            ("/gap", json!(0.5)),
            ("/gap", json!("1")),
            ("/gap", Value::Null),
            ("/stable", json!(3601)),
            ("/activity", json!("unknown")),
            ("/moment", json!("now")),
            ("/options", json!([])),
            ("/options/0/topic", json!("我去钓鱼了")),
            ("/options/0/hint", json!("爵士")),
            ("/options/0/off_game", json!(1)),
            (
                "/options/0",
                json!(["音乐", "interest", true, "爵士", "positive", true, true]),
            ),
            ("/recent", json!(["钓鱼", "湖畔镇", "low", "finish", 25])),
            ("/recent/ago", json!(1.0)),
            ("/recent/hint", Value::Null),
        ] {
            let mut input = game();
            *input.pointer_mut(path).unwrap() = value;
            assert!(!valid(&input.to_string()), "{input}");
        }
        for (path, field, value) in [
            ("", "slow", json!(false)),
            ("", "avoid_question", json!(false)),
            ("", "timing", json!("high")),
            ("", "feedback", json!({})),
            ("/options/0", "tentative", json!(false)),
            ("/options/0", "near", json!(false)),
            ("/options/0", "liked", json!("neutral")),
            ("/options/0", "reason", json!("私聊内容")),
            ("/recent", "raw", json!("玩家原话")),
        ] {
            let mut input = game();
            input.pointer_mut(path).unwrap()[field] = value;
            assert!(!valid(&input.to_string()), "{input}");
        }
    }
}
