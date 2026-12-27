//! Observation and speech have separate lifetimes. A missing HUD is not a
//! transition, and a proposed (possibly cancelled) line is not a spoken topic.
use crate::{
    knowledge,
    model::{Kind, Observation, Recognition},
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const STABLE: Duration = Duration::from_secs(2);
const SAMPLE_GAP: Duration = Duration::from_secs(4);
const FRESH: Duration = Duration::from_secs(10);
const RETURN_COOLDOWN: Duration = Duration::from_secs(90);
const TOPIC_COOLDOWN: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerReading {
    pub name: String,
    pub level: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moment {
    LevelUp { from: u8, to: u8 },
    MapChanged { from: String, to: String },
    CharacterChanged,
}

impl Moment {
    /// The caller scopes these keys by game and character.
    pub fn key(&self) -> String {
        match self {
            Self::LevelUp { to, .. } => format!("升级到{to}级"),
            Self::MapChanged { to, .. } => format!("进入{to}"),
            Self::CharacterChanged => "切换角色".into(),
        }
    }

    pub fn prompt(&self) -> String {
        match self {
            Self::LevelUp { from, to } => format!(
                "玩家刚从{from}级升到{to}级。简短恭喜一次，有相关计划就顺着计划聊一句，不要重复练级建议。"
            ),
            Self::MapChanged { from, to } => format!(
                "玩家刚从「{from}」来到「{to}」。接着玩家说过的计划聊，没说过计划才问接下来想做什么。不要替玩家决定路线。"
            ),
            Self::CharacterChanged => String::new(),
        }
    }

    pub fn fallback(&self) -> String {
        match self {
            Self::LevelUp { to, .. } => format!("恭喜，升到{to}级啦！"),
            Self::MapChanged { to, .. } => format!("到{to}了，接下来想去哪儿逛逛？"),
            Self::CharacterChanged => String::new(),
        }
    }
}

#[derive(Clone, Debug)]
struct Stable<T> {
    candidate: Option<(T, Instant)>,
    confirmed: Option<(T, Instant)>,
}

impl<T> Default for Stable<T> {
    fn default() -> Self {
        Self {
            candidate: None,
            confirmed: None,
        }
    }
}

impl<T: Eq> Stable<T> {
    fn current(&self, now: Instant) -> Option<&T> {
        let (value, seen) = self.confirmed.as_ref()?;
        (self.candidate.is_none() && now.saturating_duration_since(*seen) <= FRESH).then_some(value)
    }

    // The first stable value only establishes a baseline. Return the old
    // reading on a subsequent transition, retaining its actual sample time.
    fn update(&mut self, now: Instant, next: T) -> Option<(T, Instant)> {
        if let Some((value, seen)) = self.confirmed.as_mut()
            && *value == next
            && now.duration_since(*seen) <= FRESH
        {
            *seen = now;
            self.candidate = None;
            return None;
        }
        if let Some((candidate, since)) = &self.candidate
            && *candidate == next
            && now.duration_since(*since) <= SAMPLE_GAP
        {
            if now.duration_since(*since) < STABLE {
                return None;
            }
            self.candidate = None;
            return self.confirmed.replace((next, now));
        }
        self.candidate = Some((next, now));
        None
    }
}

// Only catalogued places can create events. A parent and a child on the same
// label agree, but two distinct parent maps are ambiguous.
pub(crate) fn map_name(game: &str, result: &Recognition) -> Option<String> {
    let mut map = None;
    for entry in result
        .matches
        .iter()
        .filter(|e| matches!(e.kind, Kind::Zone | Kind::Instance))
    {
        let id = knowledge::map_id(game, &entry.id)?;
        if map.as_ref().is_some_and(|previous| *previous != id) {
            return None;
        }
        map = Some(id);
    }
    Some(knowledge::get(game, &map?)?.name)
}

#[derive(Clone, Debug, Default)]
pub struct CompanionState {
    game: String,
    last: Option<Instant>,
    player: Stable<PlayerReading>,
    map: Stable<String>,
    last_trip: Option<(Instant, String, String)>,
    spoken: VecDeque<Spoken>,
}

impl CompanionState {
    pub fn retained_narration(&self) -> usize {
        self.spoken.len()
    }

    /// Keep recent topics across reconnects, never compare frames across them.
    pub fn reset_capture(&mut self) {
        self.last = None;
        self.player = Stable::default();
        self.map = Stable::default();
        self.last_trip = None;
    }

    pub fn player(&self, now: Instant) -> Option<&PlayerReading> {
        self.player.current(now)
    }

    /// A pending level need not change the memory scope. An unconfirmed
    /// change of name, on the other hand, immediately hides the old scope.
    pub fn character(&self, now: Instant) -> Option<&str> {
        let (player, seen) = self.player.confirmed.as_ref()?;
        if now.saturating_duration_since(*seen) > FRESH
            || self
                .player
                .candidate
                .as_ref()
                .is_some_and(|(p, _)| p.name != player.name)
        {
            return None;
        }
        Some(&player.name)
    }

    pub fn zone(&self, now: Instant) -> Option<&str> {
        self.map.current(now).map(String::as_str)
    }

    pub fn observe(
        &mut self,
        now: Instant,
        observation: &Observation,
        recognition: &Recognition,
        player: Option<&PlayerReading>,
    ) -> Option<Moment> {
        if !observation.valid()
            || self.last.is_some_and(|last| now <= last)
            || knowledge::revision(&observation.game).as_deref()
                != Some(recognition.revision.as_str())
        {
            return None;
        }
        if self.game != observation.game {
            if !self.game.is_empty() {
                *self = Self::default();
            }
            self.game.clone_from(&observation.game);
        }
        self.last = Some(now);
        let mut moment = None;
        // Player reads are less frequent than the other fields. Intervening
        // frames must neither vote for nor reset a pending level.
        if self
            .player
            .candidate
            .as_ref()
            .is_some_and(|(_, since)| now.duration_since(*since) > SAMPLE_GAP)
        {
            self.player.candidate = None;
        }
        if let Some(mut reading) = player
            .filter(|p| p.level > 0 && !p.name.trim().is_empty())
            .cloned()
        {
            if let Some((confirmed, _)) = &self.player.confirmed
                && confirmed
                    .name
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .eq(reading.name.chars().filter(|c| !c.is_whitespace()))
            {
                // A translucent nameplate can shift the OCR word boundary
                // even when all name glyphs agree. Keep the established scope.
                reading.name.clone_from(&confirmed.name);
            }
            let regression = self.player.confirmed.as_ref().is_some_and(|(p, seen)| {
                p.name == reading.name
                    && p.level > reading.level
                    && now.duration_since(*seen) <= FRESH
            });
            if regression {
                self.player.candidate = None;
            } else if let Some((old, seen)) = self.player.update(now, reading.clone()) {
                if old.name != reading.name {
                    self.map = Stable::default();
                    self.last_trip = None;
                    self.spoken.clear();
                    moment = Some(Moment::CharacterChanged);
                } else if now.duration_since(seen) <= FRESH
                    && old.level.checked_add(1) == Some(reading.level)
                {
                    moment = Some(Moment::LevelUp {
                        from: old.level,
                        to: reading.level,
                    });
                }
            }
        }
        // An apparent new character must settle before comparing maps.
        if let (Some((old, _)), Some((candidate, _))) =
            (&self.player.confirmed, &self.player.candidate)
            && old.name != candidate.name
        {
            self.map.candidate = None;
            return None;
        }
        let Some(to) = map_name(&observation.game, recognition) else {
            self.map.candidate = None;
            return moment;
        };
        if let Some((from, seen)) = self.map.update(now, to.clone())
            && now.duration_since(seen) <= FRESH
            && from != to
            && !self.last_trip.as_ref().is_some_and(|(time, a, b)| {
                now.duration_since(*time) < RETURN_COOLDOWN
                    && ((a == &from && b == &to) || (a == &to && b == &from))
            })
        {
            self.last_trip = Some((now, from.clone(), to.clone()));
            // When the same sample confirms both, celebrate once.
            moment.get_or_insert(Moment::MapChanged { from, to });
        }
        moment
    }

    /// Context is data, excludes the character name and all raw OCR text.
    pub fn context(&self, now: Instant) -> String {
        let mut topics = Vec::new();
        for spoken in self.recent(now) {
            for topic in &spoken.topics {
                if !topics.contains(topic) {
                    topics.push(*topic);
                }
            }
        }
        serde_json::json!({
            "已确认等级": self.player(now).map(|p| p.level),
            "已确认大地图": self.zone(now),
            "近期已聊": topics,
        })
        .to_string()
    }

    fn recent(&self, now: Instant) -> impl Iterator<Item = &Spoken> {
        self.spoken
            .iter()
            .rev()
            .filter(move |s| now.saturating_duration_since(s.at) < TOPIC_COOLDOWN)
    }

    pub fn said_recently(&self, now: Instant, text: &str) -> bool {
        let key = normalized(text);
        self.recent(now).any(|spoken| spoken.line == key)
    }

    /// Apply only to unsolicited narration. Direct answers, confirmed events
    /// and urgent resource warnings have their own delivery policies.
    pub fn allow_proactive(&self, now: Instant, text: &str) -> bool {
        let line = normalized(text);
        if matches!(line.as_str(), "" | "略") {
            return false;
        }
        let topics = classify(&line, &self.game);
        if topics.contains(&"角色与等级")
            || topics.contains(&"地点播报")
            || self.zone(now).is_some_and(|zone| {
                ["你在", "来到", "进入", "抵达", "到了", "位于", "当前地图"]
                    .iter()
                    .any(|verb| line.contains(&format!("{verb}{zone}")))
            })
        {
            return false;
        }
        !self
            .recent(now)
            .any(|s| s.line == line || topics.iter().any(|topic| s.topics.contains(topic)))
    }

    /// Commit only after a final line has actually reached the player.
    pub fn remember(&mut self, now: Instant, text: &str) {
        let line = normalized(text);
        if matches!(line.as_str(), "" | "略") {
            return;
        }
        if self.spoken.len() >= 32 {
            self.spoken.pop_front();
        }
        self.spoken.push_back(Spoken {
            at: now,
            topics: classify(&line, &self.game),
            line,
        });
    }
}

#[derive(Clone, Debug)]
struct Spoken {
    at: Instant,
    line: String,
    topics: Vec<&'static str>,
}

fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .take(512)
        .collect()
}

/// Short, non-identifying labels for sharing topic cooldowns across channels.
pub fn topics(text: &str) -> Vec<&'static str> {
    classify(&normalized(text), "")
}

fn classify(text: &str, game: &str) -> Vec<&'static str> {
    let has = |words: &str| words.split_whitespace().any(|word| text.contains(word));
    let mut topics = Vec::new();
    if has(
        "你的职业 你是个 你是一名 你的等级 角色等级 你当前是 你现在是 职业是 升级啦 恭喜升级 恭喜你升",
    ) || text
        .match_indices('级')
        .any(|(i, _)| text[..i].ends_with(|c: char| c.is_numeric()))
        || (game == crate::model::GAME
            && has("你是 作为 推测是 你玩的是 你用的是")
            && has("潜行者 盗贼 战士 法师 术士 牧师 猎人 德鲁伊 骑士 萨满 武僧 恶魔猎手 唤魔师"))
    {
        topics.push("角色与等级");
    }
    if has("你在地图 你现在在 你目前在 你当前在 你所在的地图 当前位置 你已进入 你来到了")
        || (has("小地图显示 小地图从")
            && !has("任务追踪显示 追踪计数 目标框显示 任务栏显示 画面显示"))
    {
        topics.push("地点播报");
    }
    if has(
        "落单 单拉 一只一只 逐只 逐个击杀 一次拉一 一次只拉 单独引 单独拉 别群拉 不要群拉 避免同时引 别引太多 同级怪 刷怪练级",
    ) {
        topics.push("单拉练级");
    }
    if has(
        "打开任务日志 查看任务日志 核对任务日志 核对任务目标 看看任务日志 查看任务追踪 确认任务目标",
    ) {
        topics.push("核对任务");
    }
    // A counter advancing is useful for direct questions. For narration,
    // group repeated progress reports, but let completion through.
    if has("还差 还剩 再杀 再打") && !has("计数已满 已完成 已收集齐") {
        if has("黑石勇士") {
            topics.push("黑石勇士进度");
        }
        if has("狗头人歹徒") {
            topics.push("狗头人进度");
        }
    }
    if has("检查拾取 记得拾取 别忘了拾取 记得摸尸") {
        topics.push("提醒拾取");
    }
    if has("接下来想 接下来打算 下一步想 下一步打算 有什么计划 准备做什么 接下来准备 还按这个计划")
    {
        topics.push("询问计划");
    }
    topics
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GAME, recognize};

    struct Replay {
        start: Instant,
        state: CompanionState,
    }

    impl Replay {
        fn new() -> Self {
            Self {
                start: Instant::now(),
                state: CompanionState::default(),
            }
        }

        fn at(&self, seconds: u64) -> Instant {
            self.start + Duration::from_secs(seconds)
        }

        fn see(&mut self, seconds: u64, map: &str, player: Option<(&str, u8)>) -> Option<Moment> {
            let observation = Observation {
                game: GAME.into(),
                minimap: map.into(),
                tracker: String::new(),
                target: String::new(),
            };
            let player = player.map(|(name, level)| PlayerReading {
                name: name.into(),
                level,
            });
            self.state.observe(
                self.at(seconds),
                &observation,
                &recognize(&observation),
                player.as_ref(),
            )
        }
    }

    #[test]
    fn level_up_needs_same_character_and_two_independent_reads() {
        let mut r = Replay::new();
        let base = Some(("临风", 26));
        let higher = Some(("临风", 27));
        assert_eq!(r.see(0, "", base), None);
        assert_eq!(r.see(2, "", base), None);
        assert_eq!(r.state.player(r.at(2)).unwrap().level, 26);
        assert_eq!(r.see(4, "", higher), None);
        assert!(r.state.player(r.at(4)).is_none());
        assert_eq!(r.state.character(r.at(4)), Some("临风"));
        assert_eq!(r.see(4, "", higher), None);
        assert_eq!(r.see(5, "", None), None);
        assert_eq!(r.see(6, "", base), None);
        assert_eq!(r.see(7, "", higher), None);
        assert_eq!(
            r.see(9, "", higher),
            Some(Moment::LevelUp { from: 26, to: 27 })
        );
        assert_eq!(r.see(8, "", base), None);
        assert_eq!(r.see(11, "", higher), None);
        assert_eq!(r.see(13, "", base), None);
        assert_eq!(r.see(15, "", base), None);
        assert_eq!(r.see(17, "", higher), None);
        assert_eq!(r.see(19, "", higher), None);
        assert_eq!(r.state.player(r.at(19)).unwrap().level, 27);
    }

    #[test]
    fn nameplate_spacing_does_not_change_the_current_character() {
        let mut r = Replay::new();
        for (t, name) in [(0, "临 风"), (2, "临 风"), (4, "临风"), (6, "临风")] {
            assert_eq!(r.see(t, "", Some((name, 46))), None);
        }
        assert_eq!(r.state.character(r.at(6)), Some("临 风"));
        assert_eq!(r.see(8, "", Some(("清风", 46))), None);
        assert_eq!(
            r.see(10, "", Some(("清风", 46))),
            Some(Moment::CharacterChanged)
        );
    }

    #[test]
    fn switching_characters_and_reconnecting_never_look_like_level_ups() {
        let mut r = Replay::new();
        for t in [0, 2] {
            assert_eq!(r.see(t, "赤脊山", Some(("临风", 26))), None);
        }
        assert_eq!(r.see(4, "闪金镇", Some(("清泉", 27))), None);
        assert!(r.state.character(r.at(4)).is_none());
        assert_eq!(
            r.see(6, "闪金镇", Some(("清泉", 27))),
            Some(Moment::CharacterChanged)
        );
        assert_eq!(r.see(8, "闪金镇", Some(("清泉", 27))), None);
        for t in [10, 12] {
            assert_eq!(r.see(t, "", Some(("清泉", 47))), None);
        }
        assert!(r.state.player(r.at(30)).is_none());
        assert!(r.state.zone(r.at(30)).is_none());
        for t in [30, 32] {
            assert_eq!(r.see(t, "西部荒野", Some(("清泉", 48))), None);
        }
        r.state.reset_capture();
        for t in [33, 35] {
            assert_eq!(r.see(t, "赤脊山", Some(("清泉", 49))), None);
        }
    }

    #[test]
    fn subzones_ambiguity_and_fast_returns_do_not_prompt_for_a_new_plan() {
        let mut r = Replay::new();
        for (t, map) in [
            (0, "湖畔镇"),
            (2, "赤脊山"),
            (4, "石堡"),
            (6, "三角路口"),
            (7, "闪金镇"),
            (8, "西部荒野 赤脊山"),
            (9, "闪金镇"),
        ] {
            assert_eq!(r.see(t, map, None), None);
        }
        assert_eq!(
            r.see(11, "北郡山谷", None),
            Some(Moment::MapChanged {
                from: "赤脊山".into(),
                to: "艾尔文森林".into()
            })
        );
        assert_eq!(r.state.zone(r.at(11)), Some("艾尔文森林"));
        for t in [12, 14] {
            assert_eq!(r.see(t, "湖畔镇", None), None);
        }
        assert_eq!(r.state.zone(r.at(14)), Some("赤脊山"));
        assert_eq!(r.see(16, "西部荒野", None), None);
        assert!(matches!(
            r.see(18, "西部荒野", None),
            Some(Moment::MapChanged { .. })
        ));
    }

    #[test]
    fn simultaneous_changes_produce_one_celebration_and_an_updated_map() {
        let mut r = Replay::new();
        for t in [0, 2] {
            r.see(t, "赤脊山", Some(("临风", 26)));
        }
        r.see(4, "西部荒野", Some(("临风", 27)));
        assert!(matches!(
            r.see(6, "西部荒野", Some(("临风", 27))),
            Some(Moment::LevelUp { .. })
        ));
        assert_eq!(r.state.zone(r.at(6)), Some("西部荒野"));
        assert_eq!(r.see(8, "西部荒野", Some(("临风", 27))), None);
    }

    #[test]
    fn intermediate_kills_do_not_repeat_or_mute_task_completion() {
        let mut state = CompanionState::default();
        let now = Instant::now();
        state.remember(now, "还差 13 名黑石勇士。");
        assert!(!state.allow_proactive(now, "还差 12 名黑石勇士。"));
        assert!(state.allow_proactive(now, "悬赏计数已满，回去交任务吧。"));
        assert!(state.allow_proactive(now, "还差 3 只狗头人歹徒。"));
    }

    #[test]
    fn proactive_cooldown_is_semantic_bounded_and_survives_recapture() {
        let mut r = Replay::new();
        for t in [0, 2, 4, 6] {
            r.see(t, "赤脊山", Some(("临风", 26)));
        }
        let now = r.at(6);
        for text in ["你是盗贼。", "你是 26 级。", "你在赤脊山。", "「略」"] {
            assert!(!r.state.allow_proactive(now, text), "{text}");
        }
        let advice = "建议挑落单的怪打。";
        assert!(r.state.allow_proactive(now, advice));
        r.state.remember(now, advice);
        assert!(!r.state.allow_proactive(now, "先单拉一只怪试试。"));
        assert!(r.state.allow_proactive(now, "刚才说要收集材料，还缺什么？"));
        let context = r.state.context(now);
        assert!(!context.contains("临风"));
        assert!(context.contains("单拉练级"));
        r.state.reset_capture();
        assert!(!r.state.allow_proactive(now, "建议，挑 落单的怪打！"));
        assert!(r.state.allow_proactive(now + TOPIC_COOLDOWN, advice));
    }
}
