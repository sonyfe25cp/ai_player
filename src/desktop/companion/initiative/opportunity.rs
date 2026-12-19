//! Local retrieval is deliberately separate from Pi's decision. Only
//! bounded public tags, timing signals and coarse preferences go to Pi.
use super::{
    Binding, ChatMoment, Companion, ConversationSeed, Duration, Initiative, Instant, Notebook,
    Pace, Recall, Value, json,
};
use azeroth_companion::{
    memory::{
        daily_chat_term, eligible_turn, game_chat_term, known_chat_term, safe_daily_concept,
        safe_game_concept,
    },
    pi::{Action, Choice, Interest},
};

const MAX_PAYLOAD: usize = 1100;
const RECENT: Duration = Duration::from_secs(15 * 60);

pub(super) struct Recent {
    at: Instant,
    subject: Option<(String, Option<String>)>,
    daily: bool,
    // A current concept can be a lookup key even while it is too
    // recent to be offered as a historical suggestion itself.
    local_link: Option<String>,
    choice: Option<Choice>,
}

pub(super) struct Opportunity {
    pub(super) options: Vec<ConversationSeed>,
    pub(super) payload: String,
    pub(super) recall: Vec<Recall>,
    pub(super) evidence: Vec<String>,
    pub(super) avoid_question: bool,
    pub(super) outside: bool,
}

fn tendency(score: i32) -> &'static str {
    match score {
        1.. => "positive",
        0 => "neutral",
        _ => "reserved",
    }
}

fn safe_term(topic: &str, term: &str, daily: bool) -> bool {
    if daily {
        daily_chat_term(topic, term)
    } else {
        known_chat_term(term)
    }
}

fn domain(daily: bool) -> &'static str {
    if daily { "外" } else { "内" }
}

fn game_word(term: &str, outside: bool) -> bool {
    game_chat_term(term)
        || (!outside && known_chat_term(term) && !daily_chat_term(term, term))
        || safe_game_concept(term, outside)
}

impl Recent {
    fn step(&self, book: &Notebook, outside: bool, learn: bool) -> Option<Value> {
        let mut info = json!({});
        if let Some((topic, hint)) = &self.subject
            && !book.blocks(topic)
            && (if self.daily {
                outside && (daily_chat_term(topic, topic) || safe_daily_concept(topic))
            } else {
                game_word(topic, outside)
            })
        {
            info["t"] = json!(topic);
            info["d"] = json!(domain(self.daily));
            if let Some(h) = hint
                && !book.blocks(h)
                && (if self.daily {
                    if daily_chat_term(topic, topic) && daily_chat_term(h, h) {
                        daily_chat_term(topic, h)
                    } else {
                        safe_daily_concept(h)
                    }
                } else {
                    game_word(h, outside)
                })
            {
                info["h"] = json!(h);
            }
        }
        if let Some(c) = self.choice {
            info["a"] = json!(match c.action {
                Action::Deepen => "深",
                Action::Ask => "问",
                Action::Share => "说",
                Action::Shift => "换",
                Action::Finish => "收",
                Action::Quiet => "静",
            });
            if learn {
                info["i"] = json!(match c.interest {
                    Interest::High => "+",
                    Interest::Neutral => "=",
                    Interest::Low => "-",
                });
            }
        }
        (!info.as_object()?.is_empty()).then_some(info)
    }
}

impl Companion {
    pub(super) fn public_label(&self, label: &str, now: Instant) -> bool {
        [
            self.profile.trim(),
            self.state.character(now).unwrap_or("").trim(),
        ]
        .iter()
        .all(|name| name.is_empty() || !label.contains(name))
    }

    /// The proactive lane never receives transcripts. Keep a public concept
    /// from the completed turn and Pi's move, not a new fact about the player.
    pub(in crate::desktop::companion) fn note_exchange(
        &mut self,
        b: &Binding,
        q: &str,
        answer: &str,
        now: Instant,
    ) {
        let d = &self.initiative;
        if !d.enabled || d.silent || d.rhythm.scope.as_ref() != Some(&b.scope) {
            return;
        }
        let choice = d.flow.choice(q);
        let quiet = choice.is_some_and(|c| c.action == Action::Quiet);
        if !eligible_turn(q, if quiet { "ok" } else { answer }) {
            return;
        }
        let book = self.notebook(b);
        if book.no_chatter() {
            return;
        }
        let local_link = self.index_exchange(b, q, answer, now, &book);
        let d = &self.initiative;
        let outside = d.outside && !book.game_only();
        let cue = d.flow.concept(q).filter(|(label, daily)| {
            (!*daily || outside) && self.public_label(label, now) && !book.blocks(label)
        });
        let mut subject = book.recent_chat_term(q, outside).or_else(|| {
            let name = d.flow.subject(q)?;
            book.recent_chat_term(name, outside)
        });
        let mut daily = subject.as_ref().is_some_and(|(t, _)| daily_chat_term(t, t));
        if let Some((label, off)) = cue {
            match &mut subject {
                Some((name, hint)) if daily == off => {
                    if name != label {
                        *hint = Some(label.to_owned());
                    }
                }
                _ => {
                    subject = Some((label.to_owned(), None));
                    daily = off;
                }
            }
        }
        if let Some((name, hint)) = &mut subject
            && hint.is_none()
            && let Some((old, previous)) = d.recent(now).and_then(|x| x.subject.as_ref())
            && name == old
        {
            hint.clone_from(previous);
        }
        if subject.is_none() && choice.is_none() {
            return;
        }
        let trail = &mut self.initiative.trail;
        trail.retain(|r| now.saturating_duration_since(r.at) < RECENT);
        if trail.len() == 4 {
            trail.pop_front();
        }
        trail.push_back(Recent {
            at: now,
            subject,
            local_link,
            daily,
            choice,
        });
    }

    /// Keep distinct sources represented in a tiny shortlist. Relevance
    /// orders retrieval only. It never commits an opening or a topic.
    pub(super) fn candidates(
        &self,
        b: &Binding,
        book: &Notebook,
        scene: &[&str],
        now: Instant,
    ) -> Vec<ConversationSeed> {
        let d = &self.initiative;
        if book.no_chatter() {
            return vec![];
        }
        let outside = d.outside && !book.game_only();
        let mut pool = book.conversation_seeds(scene, outside);
        let mut keys = std::collections::BTreeSet::new();
        pool.retain(|s| {
            (!s.off_game || outside)
                && safe_term(&s.topic, &s.topic, s.off_game)
                && book.permits_seed(&s.topic)
                && (book.permits_recall(&s.topic)
                    || s.hint.as_ref().is_some_and(|h| {
                        book.permits_recall(h) && matches!(s.kind, "interest" | "goal")
                    }))
                && !book.blocks(&s.reason)
                && !self.recent(b, &s.key, 3600)
                && self.recall_ready(b, &s.topic)
                && s.hint.as_ref().is_none_or(|h| self.recall_ready(b, h))
                && keys.insert(s.key.clone())
        });
        if pool.len() <= 4 {
            return pool;
        }
        let mut shortlist = Vec::new();
        let recent = d
            .recent(now)
            .and_then(|r| r.subject.as_ref())
            .map(|p| p.0.as_str());
        for group in 0..4 {
            if let Some(i) = pool.iter().position(|s| match group {
                0 => matches!(s.kind, "later" | "thread"),
                1 => Some(s.topic.as_str()) == recent,
                2 => s.nearby || s.kind == "goal",
                _ => s.off_game,
            }) {
                shortlist.push(pool.remove(i));
            }
        }
        shortlist.extend(pool.into_iter().take(4 - shortlist.len()));
        shortlist
    }
}

impl Initiative {
    fn recent(&self, now: Instant) -> Option<&Recent> {
        self.trail
            .back()
            .filter(|r| now.saturating_duration_since(r.at) < RECENT)
    }

    pub(super) fn last_topic(&self, now: Instant) -> Option<(&str, bool)> {
        let r = self.recent(now)?;
        let (name, hint) = r.subject.as_ref()?;
        Some((hint.as_deref().unwrap_or(name), r.daily))
    }

    pub(super) fn recent_signals<'a>(
        &'a self,
        now: Instant,
        outside: bool,
        cues: &mut Vec<&'a str>,
    ) {
        for r in self
            .trail
            .iter()
            .rev()
            .filter(|r| now.saturating_duration_since(r.at) < RECENT)
        {
            if r.choice.is_some_and(|c| {
                matches!(c.action, Action::Finish | Action::Quiet | Action::Shift)
                    || c.interest == Interest::Low
            }) {
                break;
            }
            if let Some((topic, hint)) = &r.subject
                && (!r.daily || outside)
            {
                cues.extend(r.local_link.as_deref());
                cues.extend(hint.as_deref());
                cues.push(topic);
            }
        }
    }

    pub(super) fn opportunity(
        &self,
        now: Instant,
        book: &Notebook,
        options: Vec<ConversationSeed>,
        scene: &str,
        pace: Pace,
    ) -> Option<Opportunity> {
        self.with_recall(now, book, options, scene, pace, vec![])
    }

    pub(super) fn with_recall(
        &self,
        now: Instant,
        book: &Notebook,
        mut options: Vec<ConversationSeed>,
        scene: &str,
        pace: Pace,
        mut recall: Vec<Recall>,
    ) -> Option<Opportunity> {
        let outside = self.outside && !book.game_only();
        if book.no_chatter()
            || options.len() > 4
            || (!outside && options.iter().any(|s| s.off_game))
        {
            return None;
        }
        recall.retain(|r| self.long_term && (!r.daily || outside) && book.permits_recall(&r.topic));
        recall.truncate(2);
        // A historical association has its own tag. Do not send a second,
        // numeric copy which could escape the longer recall cooldown.
        let keys: Vec<_> = options
            .iter()
            .map(|s| {
                crate::desktop::companion::fingerprint(
                    &json!([scene, s.topic, s.kind, s.hint]).to_string(),
                )
            })
            .collect();
        options.retain(|s| {
            !recall
                .iter()
                .any(|r| r.topic == s.topic || s.hint.as_ref() == Some(&r.topic))
        });
        let moment = match self.rhythm.moment(now) {
            ChatMoment::AfterTalk => "after_talk",
            ChatMoment::Exploring => "exploring",
            ChatMoment::Settled => "settled",
        };
        let avoid_question = book.quiet() || book.fact("闲聊追问") == Some("避免追问");
        let activity = self.rhythm.opportunity_state(now);
        let mut data = json!({"discover":if outside {"both"} else {"game"},"moment":moment,"activity":activity,
            "stable":self.rhythm.stable_secs(now)});
        if let Some(gap) = self.rhythm.gap(now) {
            data["gap"] = json!(gap);
        }
        if avoid_question {
            data["avoid_question"] = json!(true);
        }
        if self.learn {
            data["timing"] = json!(tendency(pace.score));
            if pace.slow {
                data["slow"] = json!(true);
            }
        }
        let zone = scene.split(" · ").next().unwrap_or_default();
        let terrain = if zone.contains(['湖', '海', '港', '湾', '岸']) {
            Some("water")
        } else if zone.contains(['山', '林', '谷', '岭', '森', '野']) {
            Some("wild")
        } else if zone.contains(['城', '镇', '村']) {
            Some("town")
        } else {
            None
        };
        if let Some(terrain) = terrain {
            data["terrain"] = json!(terrain);
        }
        if !outside && !scene.is_empty() {
            data["scene"] = json!(scene);
        }
        let trail: Vec<_> = self
            .trail
            .iter()
            .filter(|r| now.saturating_duration_since(r.at) < RECENT)
            .filter_map(|r| r.step(book, outside, self.learn))
            .collect();
        if !trail.is_empty() {
            data["trail"] = Value::Array(trail);
        }
        if self.learn {
            let directions: Vec<_> = book.feedback().directions(outside).into_iter()
                .filter(|(label, _, _)| !book.blocks(label) && !recall.iter().any(|r|r.topic==*label))
                .map(|(label, daily, score)| {
                    json!({"t":label, "d":domain(daily), "v":if score>0 {"+"} else {"-"}})
                })
                .collect();
            if !directions.is_empty() {
                data["directions"] = Value::Array(directions);
            }
        }
        if !recall.is_empty() {
            data["recall"] = Value::Array(recall.iter().map(Recall::card).collect());
        }
        if options.is_empty()
            && recall.is_empty()
            && activity == "stable"
            && ["trail", "directions", "scene", "terrain"]
                .iter()
                .all(|k| data.get(k).is_none())
        {
            return None;
        }
        // Reserve before trimming. Expired context must not make a previously
        // crowded-out option look like newly arrived evidence.
        let mut evidence = keys;
        let tag = crate::desktop::companion::fingerprint;
        evidence.push(tag(&json!(["discover", scene, outside]).to_string()));
        // Age alone and recall expiry do not constitute a new paid trigger.
        for item in &recall {
            evidence.push(tag(
                &json!(["recall", item.topic, item.kind, item.changed]).to_string()
            ));
        }
        for key in ["trail", "directions"] {
            if let Some(items) = data.get(key).and_then(Value::as_array) {
                evidence.extend(items.iter().map(|item| tag(&item.to_string())));
            }
        }
        // The shortlist and indices must always stay in sync. Omit optional
        // words first, never slice a JSON value or retry an oversized input.
        let mut cards = Vec::new();
        for seed in &options {
            let mut item = json!({"topic":seed.topic,"kind":seed.kind,"off_game":seed.off_game});
            if seed.tentative {
                item["tentative"] = json!(true);
            }
            if seed.nearby && !seed.off_game {
                item["near"] = json!(true);
            }
            if let Some(term) = &seed.hint
                && term != &seed.topic
                && term.chars().count() <= 24
                && safe_term(&seed.topic, term, seed.off_game)
                && book.permits_recall(term)
            {
                item["hint"] = json!(term);
            }
            let score = book.feedback().topic_score(&seed.key);
            if self.learn && score != 0 {
                item["liked"] = json!(tendency(score));
            }
            cards.push(item);
        }
        data["options"] = Value::Array(cards);
        if data.to_string().len() > MAX_PAYLOAD {
            for option in data["options"].as_array_mut()? {
                option.as_object_mut()?.remove("hint");
            }
        }
        while data.to_string().len() > MAX_PAYLOAD && options.len() > 1 {
            data["options"].as_array_mut()?.pop();
            options.pop();
        }
        if data.to_string().len() > MAX_PAYLOAD && recall.len() > 1 {
            recall.pop();
            data["recall"].as_array_mut()?.pop();
        }
        // Keep the latest exchange and strongest feedback even with long tags.
        for key in ["directions", "trail"] {
            while data.to_string().len() > MAX_PAYLOAD
                && data
                    .get(key)
                    .and_then(Value::as_array)
                    .is_some_and(|v| v.len() > 1)
            {
                let list = data[key].as_array_mut()?;
                if key == "trail" {
                    list.remove(0);
                } else {
                    list.pop();
                }
            }
        }
        let payload = data.to_string();
        if payload.len() > MAX_PAYLOAD {
            return None;
        }
        Some(Opportunity {
            options,
            outside,
            payload,
            recall,
            evidence,
            avoid_question,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Duration, Scope, egui};
    use super::*;
    use anyhow::Result;
    use azeroth_companion::{
        memory::{ChatReaction, Memory},
        model,
    };

    fn scope() -> Scope {
        Scope::new(model::GAME, "不外发的角色名", "mock-endpoint")
    }
    fn seed(book: &Notebook, topic: &str) -> ConversationSeed {
        book.conversation_seeds(&["赤脊山"], true)
            .into_iter()
            .find(|s| s.topic == topic)
            .unwrap()
    }
    fn payload(d: &Initiative, book: &Notebook, seed: &ConversationSeed, now: Instant) -> Value {
        let pace = Pace::for_chat(d, book, now);
        let opportunity = d
            .opportunity(now, book, vec![seed.clone()], "赤脊山 · 23级", pace)
            .unwrap();
        let raw = opportunity.payload;
        assert!(raw.len() <= MAX_PAYLOAD);
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn off_game_carries_only_a_related_word_and_the_current_feedback_bins() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        db.record_turn(
            &role,
            "我喜欢下雨天听爵士。我喜欢旅行。",
            "绝不发送这句旧回答。",
        )?;
        db.record_feedback(
            &role,
            "a",
            "闲聊·音乐",
            ChatMoment::AfterTalk,
            ChatReaction::Engaged,
        )?;
        db.record_feedback(
            &role,
            "b",
            "闲聊·旅行",
            ChatMoment::Exploring,
            ChatReaction::Declined,
        )?;
        let book = db.notebook(&role, None)?;
        let mut music = seed(&book, "音乐");
        music.reason.push_str("湖畔镇、不外发的角色名");
        let start = Instant::now();
        let mut d = Initiative::default();
        d.bind(&role);
        d.rhythm.player(start);
        let now = start + Duration::from_secs(100);
        let data = payload(&d, &book, &music, now);
        assert_eq!(data["moment"], "after_talk");
        assert!(data.get("scene").is_none());
        assert_eq!(data["options"][0]["hint"], "爵士");
        assert_eq!(data["options"][0]["liked"], "positive");
        assert_eq!(data["timing"], "positive");
        assert_eq!(data["slow"], true);
        assert!(data.get("avoid_question").is_none());
        for secret in [
            "赤脊山",
            "湖畔镇",
            "23级",
            "不外发的角色名",
            "mock-endpoint",
            "下雨天",
            "旧回答",
            "旅行",
            "我喜欢",
        ] {
            assert!(!data.to_string().contains(secret), "{secret}");
        }
        d.learn = false;
        let unlearned = payload(&d, &book, &music, now);
        assert!(unlearned.get("timing").is_none() && unlearned.get("slow").is_none());
        assert!(unlearned["options"][0].get("liked").is_none());
        Ok(())
    }

    #[test]
    fn a_location_hidden_in_daily_memory_is_not_a_daily_association() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        db.record_turn(&role, "我喜欢在湖畔镇听音乐。", "好。")?;
        let book = db.notebook(&role, None)?;
        let music = seed(&book, "音乐");
        assert!(!music.reason.contains("湖畔镇"));
        let data = payload(&Initiative::default(), &book, &music, Instant::now());
        assert!(data["options"][0].get("hint").is_none());
        assert!(!data.to_string().contains("湖畔镇"));
        assert!(data.get("scene").is_none());
        Ok(())
    }

    #[test]
    fn scene_and_feedback_are_coarse_and_silence_never_counts_as_topic_rejection() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        db.record_turn(&role, "我想去湖畔镇钓鱼。", "私有原始回复。")?;
        db.record_feedback(
            &role,
            "c",
            "闲聊·钓鱼",
            ChatMoment::Exploring,
            ChatReaction::Unanswered,
        )?;
        let book = db.notebook(&role, None)?;
        let mut fishing = seed(&book, "钓鱼");
        // The same noun is included at most once, either in reason or hint.
        fishing.reason = "接着计划自然聊聊。".into();
        let mut d = Initiative {
            outside: false,
            ..Initiative::default()
        };
        let start = Instant::now();
        let at = |n| start + Duration::from_secs(n);
        for n in 0..=120 {
            d.rhythm.observe(
                at(n),
                if n < 20 {
                    "旧场景"
                } else {
                    "不发送的原始场景|玩家名"
                }
                .into(),
                false,
            );
        }
        let now = at(120);
        let pace = Pace::for_chat(&d, &book, now);
        assert!(d.rhythm.ready_at_pace(now, None, 0, pace).is_ok());
        let data = payload(&d, &book, &fishing, now);
        assert_eq!(data["moment"], "exploring");
        assert_eq!(data["options"][0]["hint"], "湖畔镇");
        assert_eq!(data["scene"], "赤脊山 · 23级");
        assert!(data["options"][0].get("liked").is_none());
        assert_eq!(data["timing"], "reserved");
        assert_eq!(data["slow"], true);
        for secret in ["私有原始回复", "玩家名", "不发送的原始场景", "我想去"] {
            assert!(!data.to_string().contains(secret));
        }
        d.rhythm.focus(now);
        assert!(d.rhythm.ready_at_pace(now, None, 0, pace).is_err());
        assert!(d.attempts.is_empty());
        Ok(())
    }

    #[test]
    fn full_context_is_trimmed_without_a_second_attempt_when_old_cues_expire() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        let mut d = Initiative::default();
        d.bind(&role);
        let t = Instant::now();
        for (i, label) in [
            "晚风中的老式手风琴声",
            "微缩村庄的小路和灯光",
            "小屋屋顶的细碎雨点声",
            "黄昏时钟楼里的长回音",
        ]
        .iter()
        .enumerate()
        {
            db.record_concept_feedback(
                &role,
                &format!("sample-{i}"),
                &format!("闲聊·{label}"),
                true,
                ChatMoment::AfterTalk,
                ChatReaction::Engaged,
            )?;
            d.trail.push_back(Recent {
                at: t,
                subject: Some((label.to_string(), Some("旧唱片里的低音鼓点".into()))),
                daily: true,
                local_link: None,
                choice: Some(Choice {
                    interest: Interest::High,
                    action: Action::Deepen,
                }),
            });
        }
        let names = ["音乐", "电影", "美食", "阅读"];
        for name in names {
            db.record_feedback(
                &role,
                name,
                &format!("闲聊·{name}"),
                ChatMoment::AfterTalk,
                ChatReaction::Engaged,
            )?;
        }
        let book = db.notebook(&role, None)?;
        let options: Vec<_> = names
            .into_iter()
            .map(|topic| ConversationSeed {
                kind: "thread",
                topic: topic.into(),
                key: format!("闲聊·{topic}"),
                tentative: true,
                ..super::super::music_seed()
            })
            .collect();
        let ask = |d: &Initiative, at| {
            d.opportunity(
                at,
                &book,
                options.clone(),
                "湖畔镇 · 17级",
                Pace::for_chat(d, &book, at),
            )
            .unwrap()
        };
        let first = ask(&d, t);
        let info: Value = serde_json::from_str(&first.payload)?;
        assert!(first.payload.len() <= MAX_PAYLOAD);
        assert_eq!(
            info["options"].as_array().unwrap().len(),
            first.options.len()
        );
        assert!(
            first.options.len() < 4 && !first.options.is_empty(),
            "{}",
            first.payload
        );
        assert!(first.payload.contains("钟楼里的长回音"));
        assert_eq!(info["trail"].as_array().unwrap().len(), 4);
        assert_eq!(info["directions"].as_array().unwrap().len(), 4);
        assert!(d.rhythm.reserve(&first.evidence, t));
        let later = t + RECENT;
        let expired = ask(&d, later);
        assert_eq!(expired.options.len(), 4);
        assert!(!expired.payload.contains("trail"));
        assert!(!d.rhythm.reserve(&expired.evidence, later));
        Ok(())
    }

    #[test]
    fn a_question_is_discarded_without_a_retry_when_the_proposal_requires_a_statement() {
        let now = Instant::now();
        let mut d = Initiative {
            enabled: true,
            ..Initiative::default()
        };
        let role = scope();
        d.bind(&role);
        let seed = super::super::music_seed();
        let db = Memory::in_memory().unwrap();
        db.record_turn(&role, "别总以反问结尾。", "好。").unwrap();
        let book = db.notebook(&role, None).unwrap();
        let opportunity = d
            .opportunity(now, &book, vec![seed], "", Pace::for_chat(&d, &book, now))
            .unwrap();
        d.begin(
            now,
            role.clone(),
            opportunity,
            egui::Context::default(),
            |payload, _| {
                assert_eq!(
                    serde_json::from_str::<Value>(payload)?["avoid_question"],
                    true
                );
                Ok(("[1]平时更喜欢走哪条路？".into(), Some(25)))
            },
        );
        while d.running() {
            assert!(d.take_line(Instant::now(), &role).is_none());
            assert!(now.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(3));
        }
        assert_eq!((d.attempts.len(), d.total, d.tokens), (1, 1, 25));
        assert!(!d.waiting());
    }
}
