//! Only compact labels and elected facts reach an automatic turn. Raw excerpts
//! remain private to direct follow-ups, and are never used as player facts.
mod conversation;
mod evolution;
use super::{
    ChatFeedback, Insight, Memory, Scope, feedback::Sample, has, insights::Suggestion, relevance,
    short,
};
use crate::knowledge;
use anyhow::Result;
pub use conversation::{
    ConversationSeed, daily_chat_term, game_chat_term, known_chat_term, matches_chat_topic,
};
pub(super) use conversation::{daily_slot, safe_chat_topics};
pub use evolution::Evolution;
pub(super) use evolution::remember_change;
use serde_json::{Map, Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Debug)]
struct Subject {
    label: String,
    state: String,
    angle: String,
    mentions: u32,
    age: i64,
    cooling: bool,
}

/// Read the allowed layers once, resolving duplicates and deletions before
/// ranking. A second database is only opened by explicit desktop consent.
#[derive(Default, Debug)]
pub struct Notebook {
    game: String,
    facts: BTreeMap<String, String>,
    cleared_preferences: BTreeSet<String>,
    topics: Vec<String>,
    subjects: Vec<Subject>,
    completed: Vec<String>,
    turns: Vec<(String, String)>,
    guesses: Vec<Insight>,
    recently_used: BTreeSet<String>,
    chatter_keys: BTreeSet<String>,
    feedback: ChatFeedback,
    history: evolution::History,
}

impl Notebook {
    pub(super) fn load(scope: &Scope, session: &Memory, saved: Option<&Memory>) -> Result<Self> {
        let mut book = Self {
            game: scope.1.clone(),
            ..Self::default()
        };
        let mut seen = BTreeSet::new();
        let mut guesses = Vec::new();
        let mut samples = Vec::new();
        let mut redirected = BTreeSet::new();
        let mut expired_facts = BTreeSet::new();
        for db in [Some(session), saved].into_iter().flatten() {
            let mut stmt = db.0.prepare_cached(
                "SELECT kind,slot,value,age,age>ttl FROM (
                 SELECT kind,slot,value,id,unixepoch()-updated AS age,CASE
                    WHEN kind='retired' THEN 7776000
                    WHEN kind='topic' AND slot LIKE '闲聊·%' THEN 21600
                    WHEN kind='topic' THEN 1800
                    WHEN kind='inferred.spoken' THEN 600
                    WHEN kind='feedback' THEN 2592000
                    WHEN kind='inferred.goal' AND slot='计划' THEN 86400
                    WHEN kind='inferred.thread' THEN 1209600
                    WHEN kind IN ('inferred.preference','inferred.goal') THEN 2592000
                    WHEN kind='turn' OR slot IN ('计划','当前进展','近期活动') THEN 86400
                    WHEN kind='done' OR slot IN ('长期目标','长期进展') THEN 2592000
                    ELSE 9223372036854775807 END AS ttl FROM player_memory
                 WHERE scope=?1 AND kind NOT IN ('recall.trace','recall.used'))
                 WHERE age>=0 AND (age<=ttl OR (kind='fact' AND slot IN ('计划','长期目标'))
                    OR kind IN ('inferred.goal','inferred.preference','inferred.thread'))
                 ORDER BY id DESC",
            )?;
            let mut rows = stmt.query([&scope.0])?;
            while let Some(row) = rows.next()? {
                let kind: String = row.get(0)?;
                let slot: String = row.get(1)?;
                let value: String = row.get(2)?;
                let age = row.get::<_, i64>(3)?;
                let expired = row.get::<_, bool>(4)?;
                let first = seen.insert((kind.clone(), slot.clone()));
                if !first || expired {
                    // A retired subject can still have a live semantic trace.
                    // Its label is a veto, never a source of suggestions.
                    if expired && first && kind == "fact" {
                        expired_facts.insert(slot.clone());
                    }
                    if !first
                        && ((kind == "fact" && book.facts.get(&slot) == Some(&value))
                            || (kind.starts_with("inferred.")
                                && serde_json::from_str::<Suggestion>(&value)
                                    .is_ok_and(|s| guesses.contains(&s.item))))
                    {
                        continue;
                    }
                    book.history
                        .shadow(&book.game, &kind, &slot, &value, age, expired);
                    continue;
                }
                match kind.as_str() {
                    "retired" => book.history.retired(&book.game, &slot, &value, age),
                    "feedback" => {
                        if let Ok(sample) = serde_json::from_str::<Sample>(&value) {
                            samples.push((row.get::<_, i64>(3)?, sample));
                        }
                    }
                    "inferred.spoken" => {
                        book.recently_used.insert(slot);
                    }
                    "inferred.preference" | "inferred.goal" | "inferred.thread" => {
                        let Ok(s) = serde_json::from_str::<Suggestion>(&value) else {
                            continue;
                        };
                        if slot != s.item.key
                            || kind != format!("inferred.{}", s.item.kind)
                            || !s.item.valid()
                        {
                            continue;
                        }
                        // Rows are newest first *within* a layer. IDs from two
                        // different SQLite files have no ordering relationship.
                        if s.item.kind == "goal"
                            && s.replaces_goal
                            && !seen.contains(&("fact".into(), slot.clone()))
                        {
                            redirected.insert(slot.clone());
                        }
                        if !s.item.text.is_empty() {
                            book.history.stamp(&kind, &slot, age);
                            guesses.push(s.item);
                        } else if s.item.kind == "thread" {
                            book.history.withdraw_thread(&book.game, &slot);
                        }
                    }
                    "fact" if !value.is_empty() => {
                        book.history.stamp(&kind, &slot, age);
                        book.facts.insert(slot, value);
                    }
                    "fact" if slot.ends_with("偏好") || slot == "兴趣" => {
                        // A legacy inference may use a broader slot such as
                        // 兴趣. Do not let it reintroduce a forgotten detail.
                        book.cleared_preferences.insert(slot);
                    }
                    "topic" => {
                        if slot.starts_with("闲聊·") {
                            book.chatter_keys.insert(slot.clone());
                        }
                        if book.topics.len() < 5 && row.get::<_, i64>(3)? <= 1800 {
                            book.topics.push(short(&slot, 48));
                        }
                    }
                    "turn" if book.turns.len() < 6 => book.turns.push((slot, value)),
                    "done" if book.completed.len() < 3 => book.completed.push(slot),
                    _ => {}
                }
            }
            let mut subjects=db.0.prepare_cached("SELECT label,state,angle,mentions,unixepoch()-updated,
                unixepoch()-spoken BETWEEN 0 AND 600 FROM player_subjects
                WHERE scope=?1 AND unixepoch()-updated BETWEEN 0 AND 2592000 ORDER BY updated DESC,id DESC LIMIT 32")?;
            let mut rows = subjects.query([&scope.0])?;
            while let Some(row) = rows.next()? {
                let label: String = row.get(0)?;
                let mentions: u32 = row.get(3)?;
                let cooling: bool = row.get(5)?;
                if let Some(known) = book.subjects.iter_mut().find(|s| s.label == label) {
                    // One turn may have been written to both layers.
                    known.mentions = known.mentions.max(mentions);
                    known.cooling |= cooling;
                    continue;
                }
                book.subjects.push(Subject {
                    label,
                    state: row.get(1)?,
                    angle: row.get(2)?,
                    mentions,
                    age: row.get(4)?,
                    cooling,
                });
            }
        }
        book.feedback = ChatFeedback::aggregate(samples);
        for item in guesses {
            let fact_key = ("fact".to_owned(), item.key.clone());
            if item.kind != "thread"
                && seen.contains(&fact_key)
                && !expired_facts.contains(&item.key)
                && !(item.kind == "goal"
                    && redirected.contains(&item.key)
                    && book.facts.contains_key(&item.key))
            {
                continue;
            }
            if book
                .subjects
                .iter()
                .any(|s| s.state == "closed" && item.mentions(&s.label))
                || book.guesses.iter().any(|i| i.text == item.text)
                || book.facts.values().any(|v| v == &item.text)
            {
                continue;
            }
            book.guesses.push(item);
        }
        for key in redirected {
            if let Some(value) = book.facts.remove(&key) {
                let age = book.history.age("fact", &key);
                book.history
                    .shadow(&book.game, "fact", &key, &value, age, false);
            }
        }
        for (goal, step) in [("计划", "当前进展"), ("长期目标", "长期进展")] {
            if !book.facts.contains_key(goal) {
                book.facts.remove(step);
            }
        }
        Ok(book)
    }

    pub fn fact(&self, slot: &str) -> Option<&str> {
        self.facts.get(slot).map(String::as_str)
    }

    pub fn feedback(&self) -> &ChatFeedback {
        &self.feedback
    }

    pub fn explicit_facts(&self) -> Vec<String> {
        self.facts.iter().map(|(k, v)| format!("{k}={v}")).collect()
    }

    /// Input for the next summarization only. Never present it as testimony.
    pub fn insights(&self) -> Vec<Insight> {
        self.guesses.clone()
    }

    /// The direct model request already carries recent turns as role messages.
    /// Exclude their shortened SQLite copies without touching stored history.
    pub fn omit_exchange(&mut self, question: &str, answer: &str) {
        let q = short(question.trim(), 100);
        let a = short(answer.trim(), 140);
        self.turns.retain(|(user, reply)| user != &q || reply != &a);
    }

    pub fn quiet(&self) -> bool {
        self.fact("提醒频率")
            .is_some_and(|s| has(s, "别 不要 不用 少 减少"))
            || self
                .fact("交流偏好")
                .is_some_and(|s| has(s, "少说 话少 安静 不要问 别问"))
    }

    pub fn blocks(&self, text: &str) -> bool {
        self.subjects
            .iter()
            .any(|s| s.state == "closed" && text.contains(&s.label))
    }

    /// The desktop renders guesses separately with individual dismiss controls.
    pub fn player_notes(&self) -> Vec<(String, String)> {
        let mut notes = Vec::new();
        for key in ["计划", "当前进展", "长期目标", "长期进展"] {
            if let Some(v) = self.fact(key) {
                notes.push((key.to_owned(), v.to_owned()));
            }
        }
        for (key, value) in &self.facts {
            if !notes.iter().any(|(k, _)| k == key) {
                notes.push((key.clone(), value.clone()));
            }
        }
        for (state, title) in [
            ("later", "留到以后"),
            ("active", "最近聊过"),
            ("closed", "不再主动提"),
        ] {
            let items = self
                .subjects
                .iter()
                .filter(|s| s.state == state)
                .take(6)
                .map(|s| {
                    let mut text = s.label.clone();
                    if !s.angle.is_empty() {
                        text.push_str(&format!("（{}）", s.angle));
                    }
                    text
                })
                .collect::<Vec<_>>();
            if !items.is_empty() {
                notes.push((title.to_owned(), items.join("、")));
            }
        }
        if !self.completed.is_empty() {
            notes.push(("已完成".into(), self.completed.join("、")));
        }
        notes
    }

    pub fn notes(&self) -> Vec<(String, String)> {
        let mut notes = self.player_notes();
        notes.extend(self.guesses.iter().take(6).map(Insight::note));
        notes
    }

    fn candidate(&self, query: &str, scene: &[&str]) -> Option<&Subject> {
        let follow = continues(query);
        let resume = has(query, "下次 以后聊 留着 上次没 回头 改天 没聊完");
        let new_subject = has(query, "换个话题 换一个话题 聊点别的 说点别的");
        let open = has(
            query,
            "聊点什么 聊点啥 有什么想聊 随便聊聊 说点有意思 有什么有趣",
        );
        let explicit = knowledge::mentions(&self.game, query);
        let mut ranked = Vec::new();
        for (i, s) in self.subjects.iter().enumerate() {
            if s.state == "closed" || (new_subject && (i == 0 || s.cooling)) {
                continue;
            }
            let label = &s.label;
            let named = query.contains(label) || explicit.contains(label);
            let nearby = scene
                .iter()
                .any(|n| n.chars().count() > 1 && (n.contains(label) || label.contains(n)))
                || scene.first().is_some_and(|zone| {
                    knowledge::related_place(&self.game, label, zone).is_some()
                });
            let later = s.state == "later";
            // A deferred item stays parked until invited or an appropriate
            // scene change. Mere passage of time never starts a conversation.
            let score = if named {
                1000
            } else if !explicit.is_empty() {
                continue;
            } else if resume && later {
                800
            } else if open && !s.cooling && s.age >= 600 && (later || s.mentions >= 2) {
                if later { 750 } else { 700 }
            } else if follow && !new_subject && !later {
                600
            } else if (query.is_empty() || new_subject || follow)
                && nearby
                && !s.cooling
                && s.age >= 600
                && !self.quiet()
            {
                500
            } else if new_subject && !later {
                200
            } else {
                continue;
            };
            ranked.push((score, if score == 600 { 0 } else { s.mentions.min(3) }, s));
        }
        ranked.sort_by_key(|(score, count, _)| Reverse((*score, *count)));
        let (score, _, selected) = ranked.first()?;
        // An unfinished thread can be more relevant than the most recent,
        // unrelated lookup. Explicitly named and deferred subjects still win.
        if *score == 600
            && resume
            && self
                .related(query, scene)
                .iter()
                .any(|i| i.kind == "thread")
        {
            return None;
        }
        Some(selected)
    }

    // Only a player-initiated continuation can resume a parked thread.
    // Reading the notebook or proposing an interrupted reply changes nothing.
    pub fn resumed(&self, query: &str) -> Option<String> {
        if !has(
            query,
            "接着 继续 上次没 然后呢 后来呢 聊点什么 随便聊聊 讲下去",
        ) || has(query, "不想聊 先不聊 别再聊 暂时不聊 改天聊 回头再聊")
        {
            return None;
        }
        self.candidate(query, &[])
            .map(|topic| topic.label.clone())
            .or_else(|| {
                self.related(query, &[])
                    .into_iter()
                    .find(|i| i.kind == "thread")
                    .map(|i| i.key.clone())
            })
    }

    fn related(&self, query: &str, scene: &[&str]) -> Vec<&Insight> {
        let automatic = query.is_empty() || query.starts_with("【溪灯事件】");
        if automatic && self.quiet() {
            return Vec::new();
        }
        let invited = !automatic
            && (asks_memory(query)
                || continues(query)
                || has(
                    query,
                    "聊点什么 随便聊聊 聊点啥 接下来做什么 有啥推荐 适合我 按我的习惯",
                ));
        let mut found = Vec::new();
        for item in &self.guesses {
            let used = self
                .recently_used
                .contains(&format!("inferred.{}:{}", item.kind, item.key))
                || self.topics.iter().any(|t| item.mentions(t))
                || self.subjects.iter().any(|s| {
                    item.mentions(&s.label) && (s.cooling || s.age < 600 || s.state == "later")
                });
            let named = !automatic
                && (query.contains(&item.key)
                    || (!item.anchor.is_empty() && query.contains(&item.anchor)));
            let requested = !automatic && (asks_memory(query) || has(query, "上次没聊完 没讲完"));
            if used && !named && !requested {
                continue;
            }
            let nearby = scene.iter().filter(|s| s.chars().count() >= 2).any(|s| {
                if s.strip_suffix('级')
                    .is_some_and(|n| n.parse::<u16>().is_ok())
                {
                    return item.anchor == *s;
                }
                item.mentions(s)
                    || knowledge::related_place(&self.game, &item.anchor, s).is_some()
                    || (item.kind == "thread"
                        && knowledge::related_place(&self.game, &item.key, s).is_some())
            });
            let score = if named
                || (automatic && nearby && !item.anchor.is_empty() && query.contains(&item.anchor))
            {
                4
            } else if nearby && (automatic || invited) {
                3
            } else if invited {
                2
            } else if !automatic && relevance(query, &item.key, &item.text) >= 2 {
                1
            } else {
                continue;
            };
            found.push((score, item));
        }
        found.sort_by_key(|(score, _)| Reverse(*score));
        found.into_iter().map(|(_, i)| i).collect()
    }

    pub fn context(&self, query: &str, scene: &[&str]) -> String {
        let query = short(query.trim(), 120);
        let automatic = query.is_empty() || query.starts_with("【溪灯事件】");
        let mut summary = Map::new();
        let follow = continues(&query);
        let personal = asks_memory(&query);
        let changing = has(&query, "换个话题 聊点别的 别再聊 先不聊 不想聊");
        if automatic {
            // Keep personal interests out of routine vision calls. Occasional
            // small talk has its own opt-in and sends just one approved seed.
            let relevant = self
                .facts
                .iter()
                .filter(|(_, value)| daily_slot(value).is_none())
                .collect::<BTreeMap<_, _>>();
            if !relevant.is_empty() {
                summary.insert("玩家明确表达".into(), json!(relevant));
            }
        } else if !self.facts.is_empty() {
            summary.insert("玩家明确表达".into(), json!(self.facts));
        }
        if !self.topics.is_empty() {
            summary.insert("近期已聊".into(), json!(self.topics));
        }
        let avoid = self
            .subjects
            .iter()
            .filter(|s| s.state == "closed")
            .take(5)
            .map(|s| &s.label)
            .collect::<Vec<_>>();
        if !avoid.is_empty() {
            summary.insert("不主动提".into(), json!(avoid));
        }
        if !has(&query, "先不聊 暂时不聊 不想聊 别再聊 话题聊完了")
            && let Some(s) = self.candidate(if automatic { "" } else { &query }, scene)
        {
            summary.insert(
                "可续话题".into(),
                json!({
                    "主题":s.label,"上次侧重":s.angle,"稍后再聊":s.state=="later",
                    "多次提到":s.mentions>=2
                }),
            );
        }
        let skip_guesses = changing
            || has(&query, "暂时不聊 话题聊完了 改天再聊 回头再聊")
            || (automatic && summary.contains_key("可续话题"));
        if !skip_guesses {
            let mut guesses = Vec::new();
            for i in self.related(&query, scene) {
                if i.kind == "thread" {
                    if !summary.contains_key("可续话题") {
                        summary.insert(
                            "可续话题".into(),
                            json!({"主题":i.key,"推测（未确认）":i.text,"关联场景":i.anchor}),
                        );
                    }
                } else if guesses.len() < 2 {
                    guesses.push(json!({"类别":i.key,"内容":i.text,"关联场景":i.anchor}));
                }
                if automatic && (!guesses.is_empty() || summary.contains_key("可续话题")) {
                    break;
                }
            }
            if !guesses.is_empty() {
                summary.insert("模型推测（未经玩家确认）".into(), json!(guesses));
            }
        }
        if personal {
            let past=self.subjects.iter().filter(|s|s.state!="closed").take(5)
                .map(|s|json!({"主题":s.label,"侧重":s.angle,"留到以后":s.state=="later","多次提到":s.mentions>=2})).collect::<Vec<_>>();
            if !past.is_empty() {
                summary.insert("过去聊过（不等于偏好）".into(), json!(past));
            }
            if !self.completed.is_empty() {
                summary.insert("已完成的目标".into(), json!(self.completed));
            }
        }
        if !automatic && !changing {
            let mut turns = self
                .turns
                .iter()
                .filter(|(q, a)| !self.blocks(q) && !self.blocks(a))
                .map(|(q, a)| (relevance(&query, q, a), q, a))
                .filter(|(score, ..)| *score > 0 || follow)
                .collect::<Vec<_>>();
            turns.sort_by_key(|(score, ..)| Reverse(*score));
            if !turns.is_empty() {
                let pairs = turns
                    .into_iter()
                    .take(2)
                    .map(|(_, q, a)| json!({"玩家":q,"溪灯":a}))
                    .collect::<Vec<_>>();
                summary.insert("问答片段（仅作回忆，未经核实）".into(), Value::Array(pairs));
            }
        }
        if summary.is_empty() {
            String::new()
        } else {
            Value::Object(summary).to_string()
        }
    }

    /// Local fallback for memory questions and explicit statements. It needs
    /// neither a model connection nor a previously uploaded screenshot.
    pub fn local_reply(&self, query: &str) -> Option<String> {
        if asks_memory(query) {
            let categories = if has(query, "聊过 聊了 话题 说到 继续聊") {
                1
            } else if has(query, "喜欢 偏好 习惯") {
                2
            } else if has(query, "计划 目标 打算 进展") {
                3
            } else {
                0
            };
            let notes = self
                .notes()
                .into_iter()
                .filter(|(title, _)| match categories {
                    1 => matches!(title.as_str(), "最近聊过" | "留到以后"),
                    2 => title.ends_with("偏好") || title == "兴趣",
                    3 => matches!(
                        title.as_str(),
                        "计划" | "长期目标" | "当前进展" | "长期进展" | "已完成"
                    ),
                    _ => title != "不再主动提",
                })
                .take(4)
                .map(|(title, content)| format!("{title} · {content}"))
                .collect::<Vec<_>>();
            return Some(if notes.is_empty() {
                "这份档案里还没有记下这件事。".into()
            } else {
                notes.join("\n")
            });
        }
        if (continues(query) || has(query, "聊点什么 聊点啥 随便聊聊"))
            && !has(
                query,
                "别再聊 先不聊 话题聊完了 不想聊 回头再聊 下次再聊 稍后再聊 晚点再聊",
            )
            && let Some(s) = self.candidate(query, &[])
        {
            if let Some(item) = knowledge::search(&self.game, &s.label, 1).first() {
                return Some(format!("接着聊{}吧。{}", s.label, item.hint));
            }
            return Some(format!("刚才聊到了{}，你想从哪儿接着说？", s.label));
        }
        if !query.contains(['？', '?'])
            && !has(query, "怎么 如何 哪儿 哪里 是什么 多少 为啥 为什么")
        {
            use super::Change::*;
            return super::extract(query)
                .iter()
                .rev()
                .find_map(|change| match change {
                    Preference { .. } | ForgetPreference(_) => {
                        Some("好，我会按你刚说的偏好来。".into())
                    }
                    Goal(_) => Some("记下了，接下来就按这个目标聊。".into()),
                    FinishGoal(_) if self.fact("计划").or(self.fact("长期目标")).is_some() => {
                        Some("搞定啦！这件事就不再提醒你了。".into())
                    }
                    CancelGoal(_) => Some("好，先把原来的计划放下。".into()),
                    Progress(_) => Some("好，进展记下了。".into()),
                    Topic { deferred: true, .. } => Some("可以，留到下次再聊。".into()),
                    CloseTopic(_) => Some("好，先聊点别的。".into()),
                    _ => None,
                });
        }
        None
    }

    /// Congratulate a concrete target once on the confirmed level event.
    /// An OCR reading cannot itself mark a player's objective as complete.
    pub fn celebrate(&self, level: u8) -> Option<String> {
        for key in ["计划", "长期目标"] {
            if let Some(goal) = self.fact(key) {
                let goal = goal.replace(' ', "");
                if [
                    "冲到", "练到", "到达", "升到", "冲上", "升至", "达到", "冲", "升",
                ]
                .iter()
                .any(|verb| goal.contains(&format!("{verb}{level}级")))
                {
                    return Some(format!("恭喜，{level}级啦！你之前给自己定的目标到了。"));
                }
            }
        }
        None
    }

    pub fn on_arrival(&self, zone: &str) -> Option<String> {
        if self.quiet() || self.blocks(zone) {
            return None;
        }
        for slot in ["计划", "长期目标"] {
            if let Some(goal) = self.fact(slot)
                && let Some(place) = knowledge::related_place(&self.game, goal, zone)
                && !self.blocks(goal)
            {
                if place == zone {
                    return Some(format!("到{zone}啦，正好是你想来的地方。"));
                }
                return Some(format!("到{zone}啦。你之前提过的{place}就在这一带。"));
            }
        }
        if let Some(subject) = self.candidate("", &[zone])
            && let Some(reference) = knowledge::search(&self.game, &subject.label, 1).first()
            && !self.blocks(&reference.hint)
        {
            return Some(reference.hint.clone());
        }
        // A guess can select a verified fact, never supply the spoken text.
        // Ignore partial catalog matches and avoid reviving a discarded plan.
        if self.fact("计划").is_none() && self.fact("长期目标").is_none() {
            for item in self.related("", &[zone]) {
                if item.kind == "preference"
                    || has(
                        &item.text,
                        "不想 不喜欢 不太喜欢 不爱 不愿 不去 不再 别再 暂时不 讨厌 放弃 取消 避开",
                    )
                {
                    continue;
                }
                for label in [&item.key, &item.anchor] {
                    if (item.kind == "goal" && label == &item.key) || label.is_empty() {
                        continue;
                    }
                    if let Some(fact) = knowledge::search(&self.game, label, 1).first()
                        && fact.name == *label
                        && !self.blocks(&fact.hint)
                        && fact.hint.chars().count() <= 90
                    {
                        return Some(fact.hint.clone());
                    }
                }
            }
        }
        // Use a single local fact when it fits a positive preference. Do not
        // turn an unrelated plan or an explicitly disliked activity into a cue.
        let curious = ["剧情偏好", "探索偏好"]
            .iter()
            .filter_map(|key| self.fact(key))
            .any(|p| {
                has(p, "喜欢 偏好 爱 习惯") && !has(p, "不喜欢 不太喜欢 不爱 不再喜欢 讨厌 不想")
            });
        if curious
            && self.fact("计划").is_none()
            && let Some(place) = knowledge::search(&self.game, zone, 1).first()
            && place.name == zone
            && !self.blocks(&place.hint)
        {
            return Some(place.hint.clone());
        }
        None
    }
}

fn continues(query: &str) -> bool {
    has(
        query,
        "刚才 之前 上次 上面 那个 那件 那把 这个 它 继续 接着 后来 然后 还记得 怎么走 下一步 没聊完 回头再聊 留着的 换个话题 聊点别的",
    )
}
fn asks_memory(query: &str) -> bool {
    has(
        query,
        "还记得 记得我 记住了什么 记了什么 聊过什么 聊了什么 聊过哪些 聊到哪 我有什么计划 我的计划是什么 我的目标是什么 我有什么偏好 我的偏好是什么 做过什么 没聊完",
    )
}
