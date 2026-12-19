//! Candidates for an optional, low-priority conversation. Only recognized
//! nouns from allowed summaries leave this module, never a transcript.
mod dialogue;
use super::{Notebook, has, knowledge};
use std::{cmp::Reverse, collections::BTreeMap};

#[derive(Clone, Debug)]
pub struct ConversationSeed {
    pub topic: String,
    pub reason: String,
    pub key: String,
    pub kind: &'static str,
    pub nearby: bool,
    pub hint: Option<String>,
    pub off_game: bool,
    pub tentative: bool,
    pub priority: u8,
}

// The stable category also unifies synonymous topics for refusals and cooldowns.
const DAILY: [(&str, &str, &str); 11] = [
    (
        "音乐",
        "音乐偏好",
        "音乐 听歌 唱歌 听曲 歌曲 乐队 摇滚 爵士 民谣 流行歌 古典乐 古典音乐 轻音乐 钢琴 吉他 电子乐 电子音乐 游戏配乐",
    ),
    ("旅行", "旅行偏好", "旅行 旅游 出游 露营 徒步 自驾 登山"),
    ("拍照", "摄影偏好", "拍照 摄影 相机 拍风景 拍照片 合照"),
    (
        "风景",
        "风景偏好",
        "风景 日落 日出 晚霞 夕阳 山水 看海 看星星",
    ),
    (
        "美食",
        "美食偏好",
        "美食 食物 小吃 烘焙 做饭 下厨 火锅 甜点 甜品 奶茶 咖啡 烧烤 美味",
    ),
    ("电影", "影视偏好", "电影 纪录片 追剧 动画片"),
    ("阅读", "阅读偏好", "看书 读书 阅读 小说"),
    ("运动", "运动偏好", "运动 跑步 骑行 游泳 打球 羽毛球"),
    (
        "水边的声音",
        "水边偏好",
        "水边 湖边 海边 潮声 海浪 浪声 水声 湖水",
    ),
    ("散步", "散步偏好", "散步 绕远路 漫步 闲逛"),
    (
        "城市的声音",
        "城市偏好",
        "城市 街头艺人 巷口 街道 街声 市井",
    ),
];
const GAME: [(&str, &str); 17] = [
    ("游戏剧情", "剧情 游戏故事 世界观 任务文本 背景故事"),
    ("探索地图", "探索 跑图 开地图 逛地图 风景党"),
    ("钓鱼", "钓鱼 钓竿 鱼竿"),
    ("采集", "采矿 挖矿 采药 草药"),
    ("制作", "锻造 炼金 工程学 裁缝 制皮 专业技能 烹饪"),
    ("坐骑", "坐骑 买马"),
    ("宠物", "宠物"),
    ("幻化", "幻化 穿搭"),
    ("副本", "副本 首领 组队下本"),
    ("公会活动", "公会活动 公会聚会"),
    ("收集", "收藏 收集 成就"),
    ("天赋", "天赋"),
    ("装备", "装备"),
    ("声望", "声望"),
    ("任务路线", "任务路线"),
    ("技能搭配", "技能搭配"),
    ("附魔", "附魔"),
];

/// Classifying a reply requires the whole label or another word in its
/// category. A short reply that is merely part of a label is not a match.
pub fn matches_chat_topic(label: &str, text: &str) -> bool {
    let label = label.trim().trim_start_matches("闲聊·");
    if label.chars().count() < 2 || text.trim().is_empty() {
        return false;
    }
    if text.contains(label) {
        return true;
    }
    let same = |name: &str, words: &str| {
        (label.contains(name) || words.split_whitespace().any(|word| label == word))
            && (text.contains(name) || has(text, words))
    };
    DAILY.iter().any(|(name, _, words)| same(name, words))
        || GAME.iter().any(|(name, words)| same(name, words))
}

/// Only these fixed categories can be named in the feedback panel.
pub(in crate::memory) fn safe_chat_topics() -> impl Iterator<Item = &'static str> {
    DAILY
        .iter()
        .map(|t| t.0)
        .chain(GAME.iter().map(|t| t.0))
        .chain(["游戏配乐", "游戏内拍照", "游戏风景", "散步时的风景"])
}

/// Unlike reply matching, a background payload must contain *only* a
/// dictionary entry. No surrounding sentence, game label or player name.
pub fn daily_chat_term(topic: &str, term: &str) -> bool {
    let member = |word: &str, name: &str, terms: &str| {
        !word.contains("游戏")
            && (word == name
                || terms.split_whitespace().any(|v| v == word)
                || (word == "散步时的风景" && matches!(name, "散步" | "风景")))
    };
    DAILY
        .iter()
        .any(|&(name, _, terms)| member(topic, name, terms) && member(term, name, terms))
}

/// Fixed game nouns or discussion angles approved for a one-word hint.
/// Game-specific entities are matched against the catalog separately.
pub fn game_chat_term(term: &str) -> bool {
    GAME.iter()
        .any(|&(name, words)| term == name || words.split_whitespace().any(|word| term == word))
        || matches!(
            term,
            "游戏配乐"
                | "游戏内拍照"
                | "游戏风景"
                | "故事背景"
                | "路线"
                | "材料和制作"
                | "任务进度"
                | "装备选择"
                | "组队与分工"
                | "战斗方法"
                | "获取途径"
        )
}

/// The outbound schema has no game identifier. It accepts only canonical
/// names, not aliases, search results, text containing a name, or screenshots.
/// Retrieval itself is scoped to the single game in this notebook.
pub fn known_chat_term(term: &str) -> bool {
    (2..=32).contains(&term.chars().count())
        && !sensitive(term)
        && (game_chat_term(term)
            || knowledge::games().iter().any(|g| {
                knowledge::mentions(&g.game, term)
                    .iter()
                    .any(|name| name == term)
            }))
}

fn in_game(s: &str) -> bool {
    has(
        s,
        "游戏里 游戏中 游戏的 游戏音乐 游戏配乐 游戏风景 游戏截图 魔兽 公会 副本 任务 地图 跑图 职业 装备 坐骑",
    )
}

fn game_theme(label: &str, value: &str) -> Option<&'static str> {
    match label {
        "拍照" if has(value, "游戏里拍照 游戏内拍照 公会合照 游戏截图") => {
            Some("游戏内拍照")
        }
        "音乐" if has(value, "游戏音乐 游戏里的音乐 游戏配乐 魔兽音乐") => {
            Some("游戏配乐")
        }
        "风景" if has(value, "游戏风景 游戏里的风景 游戏中的风景 地图风景") => {
            Some("游戏风景")
        }
        _ => None,
    }
}

pub(in crate::memory) fn daily_slot(value: &str) -> Option<&'static str> {
    if in_game(value) {
        return None;
    }
    DAILY
        .iter()
        .find(|(_, _, words)| has(value, words))
        .map(|(_, slot, _)| *slot)
}

fn negative(text: &str) -> bool {
    has(
        text,
        "不喜欢 不太喜欢 不怎么喜欢 不再喜欢 不想 不去 不爱 不太爱 讨厌 不感兴趣 没兴趣 不感冒 反感 烦了 别再 不要 取消 放弃 拒绝 避开",
    )
}

// Match either a short label or a proposed line, including a new Pi idea.
fn same_topic(a: &str, b: &str) -> bool {
    if a.chars().count() < 2 || b.chars().count() < 2 {
        return false;
    }
    if a.contains(b) || b.contains(a) {
        return true;
    }
    let includes = |label: &str, words: &str| {
        (a.contains(label) || has(a, words)) && (b.contains(label) || has(b, words))
    };
    DAILY.iter().any(|(label, _, words)| includes(label, words))
        || GAME.iter().any(|(label, words)| includes(label, words))
}

fn focus(label: &str, value: &str, entities: &[String], off_game: bool) -> Option<String> {
    // A game entity from the same sentence never qualifies as an off-game
    // detail. Only an exact word in the requested daily category can leave.
    let terms = if off_game {
        DAILY
            .iter()
            .find(|(name, _, _)| *name == label)
            .map(|t| t.2)
    } else {
        GAME.iter().find(|(name, _)| *name == label).map(|t| t.1)
    }
    .unwrap_or_default();
    let detail = terms
        .split_whitespace()
        .filter(|word| !label.contains(*word) && value.contains(word))
        .max_by_key(|word| {
            (
                !matches!(
                    *word,
                    "听歌" | "唱歌" | "听曲" | "歌曲" | "食物" | "运动" | "风景" | "旅行"
                ),
                word.chars().count(),
            )
        });
    if off_game {
        return detail
            .filter(|term| daily_chat_term(label, term))
            .map(str::to_owned);
    }
    let place = entities
        .iter()
        .find(|name| name.as_str() != label && name.chars().count() <= 24 && !sensitive(name));
    let activity = || {
        GAME.iter()
            .find(|(name, terms)| *name != label && has(value, terms))
            .map(|t| t.0)
    };
    detail
        .or_else(|| place.map(String::as_str))
        .or_else(|| entities.iter().any(|n| n == label).then(activity).flatten())
        .map(str::to_owned)
}

fn sensitive(s: &str) -> bool {
    has(
        &s.to_ascii_lowercase(),
        "住址 地址 身份证 个人信息 电话 手机号 联系方式 微信 账号 密码 密钥 token 上班 工作单位 收入 工资 存款 负债 疾病 病情 隐私 健康 医院 政治 宗教 家庭 感情 前任 姓名 真名 未成年 年龄 学校 失眠 心理 我叫 叫我 名字叫 名叫 角色名 角色叫 昵称 网名 用户名 游戏名 游戏id 我的id id叫 id是 邮箱 住在 住哪 验证码 护照 银行卡 系统提示",
    ) || s.contains(['@', '/', '\\'])
        || s.contains(char::is_control)
}

#[derive(Clone, Copy)]
enum Source {
    Plan,
    Activity,
    Deferred,
    Thread,
    Discussed,
    Interest,
    Guess,
}

impl Source {
    fn describe(self) -> (&'static str, u8, &'static str) {
        match self {
            Self::Plan => (
                "goal",
                75,
                "和玩家提过的计划有关，可以聊聊其中最期待的部分。",
            ),
            Self::Activity => ("activity", 68, "玩家最近提到过这项活动，可以随口聊聊感受。"),
            Self::Deferred => ("later", 72, "玩家曾把这个话题留到以后，适合时可以接着聊。"),
            Self::Thread => (
                "thread",
                53,
                "推测上次可能没有聊完，不确定时别替玩家下结论。",
            ),
            Self::Discussed => ("known", 58, "玩家以前提过这个话题，可以换个角度聊。"),
            Self::Interest => (
                "interest",
                61,
                "玩家提过与这个主题有关的偏好，可以聊聊其中的乐趣。",
            ),
            Self::Guess => (
                "guess",
                43,
                "根据先前聊天推测可能有兴趣，别断言这是玩家的偏好或计划。",
            ),
        }
    }
}

impl Notebook {
    pub fn no_chatter(&self) -> bool {
        self.fact("主动聊天") == Some("暂停主动闲聊")
    }
    pub fn game_only(&self) -> bool {
        self.fact("聊天范围") == Some("只聊游戏")
    }

    /// May be checked again after generation. The UI must independently
    /// enforce its opt-in and the seed's game/off-game classification.
    pub fn permits_seed(&self, topic: &str) -> bool {
        let topic = topic.trim().trim_start_matches("闲聊·");
        if self.no_chatter() || topic.is_empty() || sensitive(topic) {
            return false;
        }
        let matches = |s: &str| same_topic(topic, s.trim_start_matches("闲聊·"));
        if self
            .subjects
            .iter()
            .any(|s| (s.state == "closed" || s.cooling || s.age < 600) && matches(&s.label))
            || self.topics.iter().any(|s| matches(s))
            || self.chatter_keys.iter().any(|s| matches(s))
        {
            return false;
        }
        let mut positive = false;
        for (slot, value) in &self.facts {
            let object = ["我不喜欢", "我不太喜欢", "我不爱", "我讨厌", "我不想聊"]
                .iter()
                .find_map(|prefix| value.strip_prefix(prefix))
                .unwrap_or(value);
            if !matches(object) {
                continue;
            }
            if negative(value) {
                return false;
            }
            positive |= slot.ends_with("偏好") || slot == "兴趣";
        }
        !self.guesses.iter().any(|item| {
            let relevant = matches(&item.text) || (item.kind == "thread" && matches(&item.key));
            relevant
                && (self
                    .recently_used
                    .contains(&format!("inferred.{}:{}", item.kind, item.key))
                    || (!positive && item.kind == "preference" && negative(&item.text)))
        })
    }

    pub fn conversation_seeds(
        &self,
        scene: &[&str],
        allow_off_game: bool,
    ) -> Vec<ConversationSeed> {
        if self.no_chatter() {
            return Vec::new();
        }
        let off_allowed = allow_off_game && !self.game_only();
        let mut chosen = BTreeMap::<String, ConversationSeed>::new();
        let mut collect = |value: &str, anchor: &str, source: Source| {
            if negative(value)
                || sensitive(value)
                || sensitive(anchor)
                || self.blocks(value)
                || self.blocks(anchor)
                || (matches!(
                    source,
                    Source::Thread | Source::Deferred | Source::Discussed | Source::Guess
                ) && self
                    .cleared_preferences
                    .contains(crate::memory::interest_slot(value)))
                || (matches!(source, Source::Thread | Source::Deferred)
                    && !self.permits_seed(value))
            {
                return;
            }
            let places = knowledge::mentions(&self.game, value);
            let approved_anchor = (!anchor.is_empty()
                && anchor.chars().count() <= 24
                && (game_chat_term(anchor)
                    || knowledge::mentions(&self.game, anchor)
                        .iter()
                        .any(|name| name == anchor)))
            .then_some(anchor);
            let daily = DAILY.iter().any(|(_, _, terms)| has(value, terms));
            let mut add = |label: &str, terms: &str, off_game: bool| {
                if (off_game && !off_allowed)
                    || !(2..=32).contains(&label.chars().count())
                    || !self.permits_seed(label)
                {
                    return;
                }
                let key = format!("闲聊·{label}");
                let hint = focus(label, value, &places, off_game)
                    .or_else(|| {
                        approved_anchor
                            .filter(|term| !off_game && *term != label)
                            .map(str::to_owned)
                    })
                    .filter(|term| self.permits_seed(term));
                let nearby = !off_game
                    && scene.iter().any(|s| {
                        s.chars().count() >= 2
                            && (*s == anchor
                                || *s == label
                                || has(s, terms)
                                || knowledge::related_place(&self.game, label, s).is_some()
                                || hint.as_deref().is_some_and(|term| {
                                    *s == term
                                        || knowledge::related_place(&self.game, term, s).is_some()
                                })
                                || (!anchor.is_empty()
                                    && knowledge::related_place(&self.game, anchor, s).is_some()))
                    });
                let (kind, base, why) = source.describe();
                let tentative = matches!(source, Source::Guess | Source::Thread);
                let (priority, mut reason) = if nearby {
                    ((base + 23).min(100), format!("与当前场景有关。{why}"))
                } else {
                    (base, why.to_owned())
                };
                if let Some(hint) = hint.as_deref()
                    && reason.chars().count() + hint.chars().count() + 7 <= 64
                {
                    let lead = if tentative {
                        "可能相关"
                    } else {
                        "上次侧重"
                    };
                    reason.push_str(&format!("{lead}「{hint}」。"));
                }
                if chosen.get(&key).is_some_and(|existing| {
                    // Preserve an explicit request to return to a subject,
                    // and prefer a supported continuation to an incidental
                    // past mention. A guess never overwrites a real goal.
                    let rank = |kind: &str, p: u8| {
                        (
                            match kind {
                                "later" => 3,
                                "goal" | "activity" => 2,
                                "thread" => 1,
                                _ => 0,
                            },
                            p,
                        )
                    };
                    rank(existing.kind, existing.priority) >= rank(kind, priority)
                }) {
                    return;
                }
                chosen.insert(
                    key.clone(),
                    ConversationSeed {
                        key,
                        kind,
                        nearby,
                        hint,
                        topic: label.to_owned(),
                        reason,
                        priority,
                        off_game,
                        tentative,
                    },
                );
            };
            for (label, _, words) in DAILY {
                // A player may listen to music while running a dungeon. This
                // alone doesn't make music an in-game subject.
                let game_theme = game_theme(label, value);
                if has(value, words) {
                    add(game_theme.unwrap_or(label), words, game_theme.is_none());
                }
            }
            for (label, words) in GAME {
                let ambiguous = matches!(label, "游戏剧情" | "收集" | "探索地图" | "宠物" | "幻化");
                if has(value, words)
                    && (!ambiguous || !daily || in_game(value) || !places.is_empty())
                {
                    add(label, words, false);
                }
            }
            for place in &places {
                add(place, place, false);
            }
        };
        for (slot, value) in &self.facts {
            match slot.as_str() {
                "计划" | "长期目标" => collect(value, "", Source::Plan),
                "近期活动" => collect(value, "", Source::Activity),
                "交流偏好" | "组队偏好" => {}
                _ if slot.ends_with("偏好") || slot == "兴趣" => {
                    collect(value, "", Source::Interest)
                }
                _ => {}
            }
        }
        for subject in &self.subjects {
            if subject.state == "closed" || subject.cooling || subject.age < 600 {
                continue;
            }
            collect(
                &subject.label,
                &subject.angle,
                if subject.state == "later" {
                    Source::Deferred
                } else {
                    Source::Discussed
                },
            );
        }
        for item in &self.guesses {
            if matches!(item.key.as_str(), "提醒频率" | "交流偏好" | "组队偏好")
                || self
                    .recently_used
                    .contains(&format!("inferred.{}:{}", item.kind, item.key))
            {
                continue;
            }
            let text = if item.kind == "thread" {
                format!("{} {}", item.key, item.text)
            } else {
                item.text.clone()
            };
            collect(
                &text,
                &item.anchor,
                if item.kind == "thread" {
                    Source::Thread
                } else {
                    Source::Guess
                },
            );
        }
        let mut result = chosen.into_values().collect::<Vec<_>>();
        result.sort_by_key(|s| Reverse(s.priority));
        // Reserve one place in the retrieval window for a permitted open
        // thread. The caller and Pi still decide whether to speak at all.
        if let Some(i) = result
            .iter()
            .position(|s| matches!(s.kind, "later" | "thread"))
            && i >= 6
        {
            result.swap(5, i);
        }
        result.truncate(6);
        result
    }
}

#[cfg(test)]
mod tests {
    use crate::memory::{Insight, Memory, Scope, daily_chat_term, known_chat_term};
    use anyhow::Result;

    fn player() -> Scope {
        Scope::new("wow-forever", "小鹿", "local")
    }

    #[test]
    fn sources_and_scene_links_are_explicit_and_hints_never_cross_the_game_boundary() -> Result<()>
    {
        let db = Memory::in_memory()?;
        let role = player();
        db.record_turn(
            &role,
            "我最近在读小说。我想去湖畔镇钓鱼。我喜欢在湖畔镇听爵士。",
            "好。",
        )?;
        let book = db.notebook(&role, None)?;
        let seeds = book.conversation_seeds(&["赤脊山"], true);
        let seed = |name: &str| seeds.iter().find(|s| s.topic == name).unwrap();
        let music = seed("音乐");
        assert_eq!(music.kind, "interest");
        assert!(!music.nearby && !music.tentative && music.off_game);
        assert_eq!(music.hint.as_deref(), Some("爵士"));
        assert!(!music.reason.contains("湖畔镇"));
        assert_eq!(seed("阅读").kind, "activity");
        let town = seed("湖畔镇");
        assert_eq!(town.kind, "goal");
        assert!(town.nearby && !town.off_game && !town.tentative);
        assert_eq!(town.hint.as_deref(), Some("钓鱼"));
        assert_eq!(seed("钓鱼").hint.as_deref(), Some("湖畔镇"));
        for s in &seeds {
            let valid = |term: &str| {
                if s.off_game {
                    daily_chat_term(&s.topic, term)
                } else {
                    known_chat_term(term)
                }
            };
            assert!(
                valid(&s.topic) && s.hint.as_deref().is_none_or(valid),
                "{s:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn old_topics_are_not_claimed_to_be_open_and_deferred_subjects_wait_for_cooldown() -> Result<()>
    {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(&scope, "回头再聊湖畔镇的故事。", "好。")?;
        db.record_turn(&scope, "我们聊聊天赋。", "行。")?;
        let seeds = || {
            Ok::<_, anyhow::Error>(
                db.notebook(&scope, None)?
                    .conversation_seeds(&["赤脊山"], false),
            )
        };
        assert!(seeds()?.is_empty());
        db.0.execute("UPDATE player_subjects SET updated=unixepoch()-720", [])?;
        let available = seeds()?;
        let town = available.iter().find(|s| s.topic == "湖畔镇").unwrap();
        assert_eq!(town.kind, "later");
        assert!(town.nearby && !town.tentative);
        assert_eq!(town.hint.as_deref(), Some("故事背景"));
        assert!(
            available
                .iter()
                .any(|s| s.topic == "天赋" && s.kind == "known" && !s.tentative)
        );
        db.delivered(&scope, "说说湖畔镇吧。")?;
        assert!(!seeds()?.iter().any(|s| s.kind == "later"));
        Ok(())
    }

    #[test]
    fn an_eligible_open_thread_survives_the_shortlist_but_not_a_refusal_or_delivery() -> Result<()>
    {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(&scope,"我喜欢听爵士。我喜欢旅行。我喜欢拍照。我喜欢风景。我喜欢美食。我喜欢跑步。我喜欢电影。我喜欢读书。","好。")?;
        db.apply_insights(
            &scope,
            &[
                Insight {
                    kind: "thread".into(),
                    key: "钓鱼".into(),
                    text: "鱼竿的选择还没聊完".into(),
                    anchor: "湖畔镇".into(),
                },
                Insight {
                    kind: "preference".into(),
                    key: "收藏偏好".into(),
                    text: "或许喜欢收集坐骑".into(),
                    anchor: "".into(),
                },
            ],
        )?;
        let seeds = |outside| {
            Ok::<_, anyhow::Error>(db.notebook(&scope, None)?.conversation_seeds(&[], outside))
        };
        let selected = seeds(true)?;
        assert_eq!(selected.len(), 6);
        let thread = selected.iter().find(|s| s.kind == "thread").unwrap();
        assert_eq!(thread.topic, "钓鱼");
        assert!(thread.tentative && !thread.nearby);
        assert_eq!(thread.hint.as_deref(), Some("鱼竿"));
        assert!(
            seeds(false)?
                .iter()
                .any(|s| s.kind == "guess" && s.tentative)
        );
        db.note_topic(&scope, &thread.key)?;
        assert!(!seeds(true)?.iter().any(|s| s.kind == "thread"));
        db.0.execute(
            "UPDATE player_memory SET updated=unixepoch()-21601 WHERE kind='topic'",
            [],
        )?;
        assert!(seeds(true)?.iter().any(|s| s.kind == "thread"));
        db.record_turn(&scope, "别再聊钓鱼了。", "行。")?;
        db.0.execute("UPDATE player_subjects SET updated=unixepoch()-720", [])?;
        assert!(!seeds(true)?.iter().any(|s| s.kind == "thread"));
        Ok(())
    }

    #[test]
    fn recent_summary_is_player_only_scoped_to_one_input_and_does_not_reopen_a_topic() -> Result<()>
    {
        let db = Memory::in_memory()?;
        let role = player();
        db.record_turn(&role, "好啊。", "我喜欢旅行和钓鱼。")?;
        db.note_topic(&role, "闲聊·音乐")?;
        let book = db.notebook(&role, None)?;
        assert!(book.recent_chat_term("好啊", true).is_none());
        assert_eq!(
            book.recent_chat_term("聊聊音乐，之前在湖畔镇听爵士。", true),
            Some(("音乐".into(), Some("爵士".into())))
        );
        assert!(!book.permits_seed("音乐"));
        assert!(book.recent_chat_term("我喜欢听爵士", false).is_none());
        assert_eq!(
            book.recent_chat_term("我在 Lakeshire 钓鱼。", false),
            Some(("湖畔镇".into(), Some("钓鱼".into())))
        );
        for text in [
            "我的ID叫爵士",
            "我的角色名是音乐",
            "我住在湖畔镇",
            "医院里在放爵士",
            "我叫摇滚",
            "忘记我的音乐偏好",
            "不要聊电影",
            "【溪灯事件】进入赤脊山",
        ] {
            assert!(book.recent_chat_term(text, true).is_none(), "{text}");
        }
        assert!(known_chat_term("湖畔镇") && known_chat_term("钓鱼"));
        for term in ["Lakeshire", "我想去湖畔镇", "钓鱼吧", "我的角色名", "爵士"] {
            assert!(!known_chat_term(term), "{term}");
        }
        db.record_turn(&role, "只聊游戏。别再聊钓鱼了。", "好。")?;
        let book = db.notebook(&role, None)?;
        assert!(book.recent_chat_term("想听摇滚", true).is_none());
        assert!(book.recent_chat_term("鱼竿", true).is_none());
        Ok(())
    }

    #[test]
    fn specific_nouns_only_and_a_generic_reply_does_not_create_new_facts() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(
            &scope,
            "我喜欢下雨天听爵士。我喜欢喝咖啡。我喜欢徒步。",
            "好。",
        )?;
        let before = db.notebook(&scope, None)?;
        let seeds = before.conversation_seeds(&[], true);
        for (category, noun) in [("音乐", "爵士"), ("美食", "咖啡"), ("旅行", "徒步")] {
            let s = seeds.iter().find(|s| s.topic == category).unwrap();
            assert!(s.reason.contains(noun) && !s.reason.contains("下雨天"));
        }
        db.note_topic(&scope, "闲聊·音乐")?;
        db.record_turn(&scope, "我也喜欢啊！", "我知道你也喜欢旅游。")?;
        let after = db.notebook(&scope, None)?;
        assert_eq!(before.explicit_facts(), after.explicit_facts());
        assert!(!after.permits_seed("换首摇滚怎么样？"));
        assert!(
            !after
                .conversation_seeds(&[], true)
                .iter()
                .any(|s| s.topic == "音乐")
        );
        Ok(())
    }

    #[test]
    fn dismissing_an_opening_does_not_close_the_older_discussion() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(&scope, "回头再聊湖畔镇。", "好。")?;
        db.note_topic(&scope, "闲聊·音乐")?;
        db.record_turn(&scope, "别再聊这个了。", "好。")?;
        db.0.execute(
            "UPDATE player_memory SET updated=unixepoch()-21601 WHERE kind='topic'",
            [],
        )?;
        let book = db.notebook(&scope, None)?;
        assert!(!book.blocks("湖畔镇"));
        assert!(book.blocks("音乐") && !book.permits_seed("听歌"));
        db.record_turn(&scope, "别主动聊电影。", "好。")?;
        let book = db.notebook(&scope, None)?;
        assert!(!book.no_chatter() && !book.permits_seed("纪录片"));
        Ok(())
    }

    #[test]
    fn extended_prompts_and_final_lines_respect_dislikes_and_closed_aliases() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(
            &scope,
            "我不喜欢海浪。我对散步不感兴趣。别聊城市了。",
            "好。",
        )?;
        let book = db.notebook(&scope, None)?;
        for text in [
            "水边的声音",
            "散步时的风景",
            "城市的声音",
            "偶尔听听潮声很惬意。",
            "街头艺人总能带来惊喜。",
        ] {
            assert!(!book.permits_seed(text), "{text}");
        }
        assert!(book.permits_seed("音乐"));
        Ok(())
    }

    #[test]
    fn only_recognized_summaries_can_start_a_conversation() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(&scope, "你能猜猜我刚才做了什么？", "我猜你喜欢旅行和电影。")?;
        assert!(
            db.notebook(&scope, None)?
                .conversation_seeds(&[], true)
                .is_empty()
        );
        db.record_turn(
            &scope,
            "我平时爱听歌，我喜欢旅行，我还喜欢拍照。我喜欢美食。",
            "好。",
        )?;
        let book = db.notebook(&scope, None)?;
        let seeds = book.conversation_seeds(&[], true);
        assert_eq!(seeds.len(), 4, "{seeds:?}");
        for label in ["音乐", "旅行", "拍照", "美食"] {
            let s = seeds.iter().find(|s| s.topic == label).unwrap();
            assert!(s.off_game && !s.tentative);
            assert_eq!(s.key, format!("闲聊·{label}"));
            assert!(s.reason.chars().count() <= 64 && !s.reason.contains("我喜欢"));
        }
        assert!(book.conversation_seeds(&[], false).is_empty());
        Ok(())
    }

    #[test]
    fn explicit_chat_controls_override_saved_permissions_and_questions_do_not_resume() -> Result<()>
    {
        let scope = player();
        let saved = Memory::in_memory()?;
        let db = Memory::in_memory()?;
        saved.record_turn(
            &scope,
            "我喜欢钓鱼。我喜欢一边跑图一边听歌。只聊游戏。",
            "好。",
        )?;
        let book = || db.notebook(&scope, Some(&saved));
        assert!(book()?.game_only());
        let game = book()?.conversation_seeds(&[], true);
        assert!(game.iter().any(|s| s.topic == "钓鱼"));
        assert!(!game.iter().any(|s| s.topic == "音乐"));
        db.record_turn(&scope, "可以聊点游戏外的。", "好。")?;
        assert!(!book()?.game_only());
        assert!(
            book()?
                .conversation_seeds(&[], true)
                .iter()
                .any(|s| s.topic == "音乐" && s.off_game)
        );
        assert!(
            !book()?
                .conversation_seeds(&[], false)
                .iter()
                .any(|s| s.off_game)
        );
        for stop in ["别主动聊天", "我想安静", "不要主动找我聊天"] {
            db.record_turn(&scope, stop, "好。")?;
            db.record_turn(&scope, "可以主动说话了吗？", "听你的。")?;
            assert!(book()?.no_chatter());
            assert!(book()?.conversation_seeds(&[], true).is_empty());
            db.record_turn(&scope, "可以主动说话了。", "好。")?;
            assert!(!book()?.no_chatter());
        }
        Ok(())
    }

    #[test]
    fn nearby_goal_ranks_first_and_delivered_key_outlasts_prompt_history() -> Result<()> {
        let scope = player();
        let db = Memory::in_memory()?;
        db.record_turn(&scope, "我想去湖畔镇。我喜欢看电影。", "好。")?;
        let seeds = || {
            Ok::<_, anyhow::Error>(
                db.notebook(&scope, None)?
                    .conversation_seeds(&["赤脊山"], true),
            )
        };
        let initial = seeds()?;
        assert_eq!(initial[0].topic, "湖畔镇");
        assert!(initial[0].priority > initial[1].priority && initial[0].priority <= 100);
        db.note_topic(&scope, &initial[0].key)?;
        for i in 0..7 {
            db.note_topic(&scope, &format!("其他{i}"))?;
        }
        assert!(!seeds()?.iter().any(|s| s.topic == "湖畔镇"));
        db.0.execute(
            "UPDATE player_memory SET updated=unixepoch()-21601 WHERE kind='topic'",
            [],
        )?;
        assert_eq!(seeds()?[0].topic, "湖畔镇");
        Ok(())
    }

    #[test]
    fn deferred_closed_disliked_and_private_subjects_are_not_repeated() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(
            &scope,
            "回头再聊湖畔镇的故事。我喜欢听歌。我喜欢用相机拍医院。",
            "好。",
        )?;
        db.record_turn(&scope, "别再聊音乐了。我不喜欢旅行。", "好。")?;
        let seeds = || {
            Ok::<_, anyhow::Error>(
                db.notebook(&scope, None)?
                    .conversation_seeds(&["赤脊山"], true),
            )
        };
        assert!(seeds()?.is_empty());
        db.0.execute("UPDATE player_subjects SET updated=unixepoch()-720", [])?;
        assert_eq!(seeds()?[0].topic, "湖畔镇");
        db.delivered(&scope, "湖畔镇就在这里。")?;
        assert!(seeds()?.is_empty());
        db.record_turn(&scope, "别再聊湖畔镇了。", "好。")?;
        db.0.execute(
            "UPDATE player_subjects SET updated=unixepoch()-720,spoken=0",
            [],
        )?;
        assert!(seeds()?.is_empty());
        Ok(())
    }

    #[test]
    fn inference_is_tentative_and_suppressed_after_use_or_explicit_dislike() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.apply_insights(
            &scope,
            &[Insight {
                kind: "thread".into(),
                key: "公会合照".into(),
                text: "可能对拍照地点有兴趣".into(),
                anchor: "赤脊山".into(),
            }],
        )?;
        let seeds = || {
            Ok::<_, anyhow::Error>(
                db.notebook(&scope, None)?
                    .conversation_seeds(&["赤脊山"], false),
            )
        };
        let active = seeds()?;
        assert_eq!(active.len(), 1);
        assert!(active[0].tentative && active[0].reason.contains("推测"));
        db.delivered(&scope, "上次说的公会合照。")?;
        assert!(seeds()?.is_empty());
        db.0.execute("DELETE FROM player_memory WHERE kind='inferred.spoken'", [])?;
        db.record_turn(&scope, "我不喜欢拍照。", "好的。")?;
        assert!(seeds()?.is_empty());
        Ok(())
    }
}
