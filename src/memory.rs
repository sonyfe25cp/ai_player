//! Conversation excerpts come only from authorized, completed player turns.
//! Optional chat feedback is a separate signal, never a dialogue excerpt.
mod concept;
mod extract;
mod feedback;
mod insights;
mod notebook;
mod recall;
use crate::knowledge;
use anyhow::{Result, ensure};
pub use concept::{safe_chat_concept, safe_daily_concept, safe_game_concept};
use extract::{Change, extract};
pub use feedback::{ChatFeedback, ChatMoment, ChatReaction};
pub use insights::Insight;
pub use notebook::{
    ConversationSeed, Evolution, Notebook, daily_chat_term, game_chat_term, known_chat_term,
    matches_chat_topic,
};
pub use recall::{Recall, Trace};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use std::{
    collections::BTreeSet,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    time::Duration,
};

/// An optional reflection can refer to a broad category, never an arbitrary
/// location, player-supplied key, opening or transcript as a topic label.
pub fn chat_category(key: &str) -> Option<&'static str> {
    let label = key.strip_prefix("闲聊·").unwrap_or(key);
    notebook::safe_chat_topics().find(|&s| s == label)
}

/// The destination identifies the authorized provider/model, never an API key.
/// JSON encoding keeps separator characters in any of the three names distinct.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Scope(String, String);

impl Scope {
    pub fn game(&self) -> &str {
        &self.1
    }

    pub fn new(game: &str, character: &str, destination: &str) -> Self {
        Self(
            json!([game.trim(), character.trim(), destination.trim()]).to_string(),
            game.trim().to_owned(),
        )
    }
}

pub struct Memory(Connection);

/// A direct request can change the current reply straight away. Only the
/// existing completed-turn path may persist that choice.
pub fn avoid_chat_questions(query: &str) -> Option<bool> {
    extract(query)
        .into_iter()
        .rev()
        .find_map(|change| match change {
            Change::Preference {
                slot: "闲聊追问",
                value,
            } => Some(value == "避免追问"),
            _ => None,
        })
}

/// Explicit goals and their outcomes delimit the user evidence a delayed
/// model result may use to redirect an older plan.
pub fn explicit_goal_turn(question: &str) -> bool {
    extract(question).iter().any(|c| {
        matches!(
            c,
            Change::Goal(_) | Change::CancelGoal(_) | Change::FinishGoal(_)
        )
    })
}

/// Shared by turn storage and the optional asynchronous summarizer. The host
/// must also check the original turn's consent, identity and completion.
pub fn eligible_turn(question: &str, answer: &str) -> bool {
    let (question, answer) = (question.trim(), answer.trim());
    !question.is_empty()
        && !answer.is_empty()
        && !question.starts_with("【溪灯事件】")
        && !matches!(answer, "略" | "「略」" | "略。")
        && ![question, answer].iter().any(|s| {
            has(
                &s.to_ascii_lowercase(),
                "密码 身份证 手机号 验证码 密钥 住址 账号 token apikey api_key api-key bearer sk-",
            )
        })
}

impl Memory {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_millis(150))?;
        db.execute_batch(
            "PRAGMA trusted_schema = OFF;
             PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS player_memory (
                 id INTEGER PRIMARY KEY,
                 scope TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 slot TEXT NOT NULL,
                 value TEXT NOT NULL,
                 updated INTEGER NOT NULL DEFAULT (unixepoch()),
                 UNIQUE(scope, kind, slot)
             );
             CREATE TABLE IF NOT EXISTS player_subjects (
                 id INTEGER PRIMARY KEY,
                 scope TEXT NOT NULL,
                 label TEXT NOT NULL,
                 state TEXT NOT NULL,
                 angle TEXT NOT NULL,
                 mentions INTEGER NOT NULL,
                 signature INTEGER NOT NULL,
                 updated INTEGER NOT NULL DEFAULT (unixepoch()),
                 spoken INTEGER NOT NULL DEFAULT 0,
                 UNIQUE(scope,label)
             );",
        )?;
        Ok(Self(db))
    }

    /// A new answer to the same question supersedes the old excerpt. Facts
    /// come exclusively from the player's own explicit statements.
    pub fn record_turn(&self, scope: &Scope, question: &str, answer: &str) -> Result<()> {
        let (question, answer) = (question.trim(), answer.trim());
        if !eligible_turn(question, answer) {
            return Ok(());
        }
        self.write_statement(scope, question, Some(answer))
    }

    /// Only for a completed, deliberately silent reply. A player's explicit
    /// preferences still apply. Never invent an assistant turn or spoken topic.
    pub fn record_silent_statement(&self, scope: &Scope, question: &str) -> Result<()> {
        if !eligible_turn(question, "ok") {
            return Ok(());
        }
        self.write_statement(scope, question.trim(), None)
    }

    fn write_statement(&self, scope: &Scope, question: &str, answer: Option<&str>) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        let changes = extract(question);
        let entities = if safe_subject(question) {
            knowledge::mentions(&scope.1, question)
        } else {
            vec![]
        };
        let mut tracked = BTreeSet::new();
        let mut control = false;
        let mut goal_statement = false;
        for change in changes {
            match change {
                Change::Preference { slot, value } => {
                    let slot = if slot == "兴趣" {
                        interest_slot(&value)
                    } else {
                        slot
                    };
                    put(&tx, scope, "fact", slot, &short(&value, 64))?;
                }
                Change::ForgetPreference(slot) => {
                    // Blank values also mask an older record in a second store.
                    let slot = if slot == "兴趣" {
                        interest_slot(question)
                    } else {
                        slot
                    };
                    let slots: &[&str] = if slot == "兴趣" {
                        &[
                            "兴趣",
                            "剧情偏好",
                            "探索偏好",
                            "专业偏好",
                            "战斗偏好",
                            "收藏偏好",
                            "音乐偏好",
                            "旅行偏好",
                            "风景偏好",
                            "美食偏好",
                            "摄影偏好",
                            "影视偏好",
                            "阅读偏好",
                            "运动偏好",
                            "水边偏好",
                            "散步偏好",
                            "城市偏好",
                        ]
                    } else {
                        &[slot]
                    };
                    for key in slots {
                        put(&tx, scope, "fact", key, "")?;
                    }
                }
                Change::Goal(value) => {
                    goal_statement = true;
                    let slot = if long_term(&value) {
                        "长期目标"
                    } else {
                        "计划"
                    };
                    if active(&tx, scope, slot)?.as_deref() != Some(&value) {
                        put(&tx, scope, "fact", progress_slot(slot), "")?;
                    }
                    put(&tx, scope, "fact", slot, &short(&value, 80))?;
                }
                Change::Progress(value) => {
                    goal_statement = true;
                    if let Some((slot, _, true)) = select_goal(&tx, scope, &value)? {
                        put(&tx, scope, "fact", progress_slot(slot), &short(&value, 64))?;
                    } else if has(
                        &value,
                        "我最近在 我正在 我这周在 我这几天在 我目前在 我在刷 我在做",
                    ) {
                        put(&tx, scope, "fact", "近期活动", &short(&value, 64))?;
                    }
                }
                Change::FinishGoal(ref clause) | Change::CancelGoal(ref clause) => {
                    goal_statement = true;
                    put(&tx, scope, "fact", "近期活动", "")?;
                    if let Some((slot, goal, explicit)) = select_goal(&tx, scope, clause)? {
                        if explicit && matches!(change, Change::FinishGoal(_)) {
                            put(&tx, scope, "done", &goal, "")?;
                            trim_history(&tx, scope, "done", 6)?;
                        }
                        put(&tx, scope, "fact", slot, "")?;
                        put(&tx, scope, "fact", progress_slot(slot), "")?;
                    } else if active(&tx, scope, "计划")?.is_none()
                        && active(&tx, scope, "长期目标")?.is_none()
                    {
                        // A cancellation in a session where disk recall was disabled
                        // must not resurrect an old plan when read access returns.
                        let slot = if long_term(clause) {
                            "长期目标"
                        } else {
                            "计划"
                        };
                        put(&tx, scope, "fact", slot, "")?;
                        put(&tx, scope, "fact", progress_slot(slot), "")?;
                    }
                }
                Change::Topic { label, deferred } => {
                    control |= deferred;
                    // "死亡矿井的剧情" is one subject with an angle, not two distinct interests.
                    if !deferred
                        && !entities.is_empty()
                        && matches!(
                            label.as_str(),
                            "副本" | "剧情" | "装备" | "天赋" | "技能搭配" | "任务路线"
                        )
                    {
                        continue;
                    }
                    track(
                        &tx,
                        scope,
                        &label,
                        if deferred { "later" } else { "active" },
                        question,
                        &mut tracked,
                    )?;
                }
                Change::CloseTopic(label) => {
                    control = true;
                    track(&tx, scope, &label, "closed", question, &mut tracked)?;
                }
            }
        }
        // Use the exact game vocabulary to remember subjects for which there
        // is no dedicated grammar. A goal by itself is not a discussion.
        if !control
            && !goal_statement
            && safe_subject(question)
            && !has(
                question,
                "我喜欢 我不喜欢 我讨厌 我更喜欢 别再 别总 不想听 忘记 忘掉",
            )
        {
            for label in entities {
                track(&tx, scope, &label, "active", question, &mut tracked)?;
            }
        }
        tx.execute(
            "DELETE FROM player_subjects WHERE id IN (SELECT id FROM player_subjects
             WHERE scope=?1 ORDER BY updated DESC,id DESC LIMIT -1 OFFSET 32)",
            [&scope.0],
        )?;
        let Some(answer) = answer else {
            tx.commit()?;
            return Ok(());
        };
        mark_spoken(&tx, scope, answer)?;
        // Use the same non-identifying labels as the live speech gate. The
        // assistant can supply a topic, never a player preference or goal.
        let topics = crate::companion_state::topics(answer);
        if !topics.is_empty() {
            for topic in topics {
                put(&tx, scope, "topic", topic, "")?;
            }
            trim_history(&tx, scope, "topic", 32)?;
        }
        put(
            &tx,
            scope,
            "turn",
            &short(question, 100),
            &short(answer, 140),
        )?;
        trim_history(&tx, scope, "turn", 6)?;
        tx.commit()?;
        Ok(())
    }

    /// Record the semantic topic after delivery, not a proposed utterance.
    pub fn note_topic(&self, scope: &Scope, topic: &str) -> Result<()> {
        let topic = topic.trim();
        if topic.is_empty() {
            return Ok(());
        }
        ensure!(topic.chars().count() <= 128, "话题标记过长");
        let tx = self.0.unchecked_transaction()?;
        put(&tx, scope, "topic", topic, "")?;
        trim_history(&tx, scope, "topic", 32)?;
        tx.commit()?;
        Ok(())
    }

    pub fn has_recent_topic(&self, scope: &Scope, topic: &str, within_secs: u64) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM player_memory
             WHERE scope=?1 AND kind='topic' AND slot=?2
             AND unixepoch()-updated BETWEEN 0 AND ?3)",
            params![
                scope.0,
                topic.trim(),
                i64::try_from(within_secs).unwrap_or(i64::MAX)
            ],
            |row| row.get(0),
        )?)
    }

    /// The session takes priority over the optional, explicitly granted store.
    pub fn notebook(&self, scope: &Scope, saved: Option<&Self>) -> Result<Notebook> {
        Notebook::load(scope, self, saved)
    }

    pub fn preference_context(&self, scope: &Scope) -> Result<String> {
        self.context(scope, "")
    }
    pub fn context(&self, scope: &Scope, query: &str) -> Result<String> {
        Ok(self.notebook(scope, None)?.context(query, &[]))
    }

    /// Move an explicitly resumed subject back to the front. Do not add a
    /// mention to the evidence count for a pronoun or an assistant reply.
    pub fn resume(&self, scope: &Scope, label: &str) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute(
            "UPDATE player_subjects SET state='active',updated=unixepoch(),spoken=unixepoch(),
             id=(SELECT coalesce(max(id),0)+1 FROM player_subjects)
             WHERE scope=?1 AND label=?2 AND state<>'closed'",
            params![scope.0, label],
        )?;
        insights::mark(&tx, scope, label)?;
        tx.commit()?;
        Ok(())
    }

    /// A delivered comment can use a subject but cannot create one.
    pub fn delivered(&self, scope: &Scope, text: &str) -> Result<()> {
        mark_spoken(&self.0, scope, text)
    }

    pub fn forget(&self, scope: &Scope) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute("DELETE FROM player_memory WHERE scope=?1", [&scope.0])?;
        tx.execute("DELETE FROM player_subjects WHERE scope=?1", [&scope.0])?;
        tx.commit()?;
        Ok(())
    }

    pub fn clear(&self) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute("DELETE FROM player_memory", [])?;
        tx.execute("DELETE FROM player_subjects", [])?;
        tx.commit()?;
        Ok(())
    }
}

fn put(db: &Connection, scope: &Scope, kind: &str, slot: &str, value: &str) -> Result<()> {
    notebook::remember_change(db, scope, kind, slot, value)?;
    if kind == "fact" {
        // A newer player correction invalidates the earlier model revision,
        // including its permission to supersede a still older goal.
        db.execute(
            "DELETE FROM player_memory WHERE scope=?1 AND slot=?2
             AND kind IN ('inferred.goal','inferred.preference')",
            params![scope.0, slot],
        )?;
    }
    db.execute(
        "INSERT OR REPLACE INTO player_memory(scope,kind,slot,value) VALUES(?1,?2,?3,?4)",
        params![scope.0, kind, slot, value],
    )?;
    Ok(())
}

fn trim_history(db: &Connection, scope: &Scope, kind: &str, keep: i64) -> Result<()> {
    db.execute(
        "DELETE FROM player_memory WHERE id IN (
             SELECT id FROM player_memory WHERE scope=?1 AND kind=?2 ORDER BY id DESC LIMIT -1 OFFSET ?3
         )",
        params![scope.0, kind, keep],
    )?;
    Ok(())
}

fn short(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn has(text: &str, words: &str) -> bool {
    words.split_whitespace().any(|word| text.contains(word))
}

// A small number of recent turns does not need an embedding index. Compare
// adjacent characters so unsegmented Chinese works without a tokenizer.
fn relevance(query: &str, question: &str, answer: &str) -> usize {
    let mut score = 0;
    let mut chars = query.char_indices().peekable();
    while let Some((i, first)) = chars.next() {
        if let Some(&(_, second)) = chars.peek()
            && first.is_alphanumeric()
            && second.is_alphanumeric()
        {
            let pair = &query[i..i + first.len_utf8() + second.len_utf8()];
            score += usize::from(question.contains(pair)) * 2 + usize::from(answer.contains(pair));
        }
    }
    score
}

fn interest_slot(value: &str) -> &'static str {
    if let Some(slot) = notebook::daily_slot(value) {
        slot
    } else if has(value, "剧情 故事 世界观 背景 任务文本") {
        "剧情偏好"
    } else if has(value, "探索 风景 逛 跑图 地图 旅行") {
        "探索偏好"
    } else if has(
        value,
        "钓鱼 采矿 挖矿 采药 烹饪 制皮 锻造 专业 炼金 裁缝 附魔 工程",
    ) {
        "专业偏好"
    } else if has(value, "收集 收藏 坐骑 宠物 幻化") {
        "收藏偏好"
    } else if has(value, "副本 输出 坦克 治疗 近战 远程 打怪 群拉") {
        "战斗偏好"
    } else {
        "兴趣"
    }
}
fn long_term(text: &str) -> bool {
    has(
        text,
        "长期 长远 最终 这周 这个月 本周 这星期 下周 以后 慢慢 将来 赛季 总有一天 满级 毕业",
    ) && !has(text, "今天 今晚 这次 这趟")
}
fn progress_slot(slot: &str) -> &'static str {
    if slot == "计划" {
        "当前进展"
    } else {
        "长期进展"
    }
}
fn active(db: &Connection, scope: &Scope, slot: &str) -> Result<Option<String>> {
    Ok(effective_goal(db, scope, slot)?.and_then(|(value, explicit)| explicit.then_some(value)))
}

// A completion can retire a proposed goal, but it cannot turn an older,
// superseded player statement into a newly completed achievement.
fn effective_goal(db: &Connection, scope: &Scope, slot: &str) -> Result<Option<(String, bool)>> {
    let mut stmt = db.prepare_cached(
        "SELECT kind,value FROM player_memory WHERE scope=?1
        AND kind IN ('fact','inferred.goal') AND slot=?2
        AND unixepoch()-updated BETWEEN 0 AND CASE WHEN slot='长期目标' THEN 2592000 ELSE 86400 END
        ORDER BY id DESC",
    )?;
    let mut rows = stmt.query(params![scope.0, slot])?;
    let mut inferred = None;
    while let Some(row) = rows.next()? {
        let value: String = row.get(1)?;
        if row.get::<_, String>(0)? == "fact" {
            if value.is_empty() {
                return Ok(None);
            }
            return Ok(Some((value, true)));
        }
        if let Ok(s) = serde_json::from_str::<insights::Suggestion>(&value) {
            inferred = (!s.item.text.is_empty()).then_some((s.item.text, false));
            if s.replaces_goal {
                break;
            }
        }
    }
    Ok(inferred)
}

fn select_goal(
    db: &Connection,
    scope: &Scope,
    text: &str,
) -> Result<Option<(&'static str, String, bool)>> {
    let mut candidates = Vec::new();
    let explicit = knowledge::mentions(&scope.1, text);
    for slot in ["计划", "长期目标"] {
        if let Some((goal, is_explicit)) = effective_goal(db, scope, slot)? {
            let labels = knowledge::mentions(&scope.1, &goal);
            let direct = explicit.iter().any(|q| labels.contains(q));
            let same_activity = [
                "金币 攒钱 攒 买马 存钱 存款",
                "升级 满级 冲级 练级 升到 级",
                "钓鱼 钓竿 鱼竿",
                "采矿 挖矿 矿石",
                "采药 草药",
                "任务 交了 交完",
                "副本 通关 首领",
            ]
            .iter()
            .any(|words| has(text, words) && has(&goal, words));
            if !direct
                && !same_activity
                && (!explicit.is_empty() || (slot == "计划" && long_term(text)))
            {
                continue;
            }
            let score = usize::from(direct) * 1000
                + usize::from(same_activity) * 50
                + usize::from(slot == "长期目标" && long_term(text)) * 100
                + relevance(text, &goal, "");
            candidates.push((score, slot, goal, is_explicit));
        }
    }
    candidates.sort_by_key(|(score, ..)| std::cmp::Reverse(*score));
    Ok(candidates
        .into_iter()
        .next()
        .map(|(_, slot, goal, explicit)| (slot, goal, explicit)))
}

fn safe_subject(text: &str) -> bool {
    !text.contains(['“', '”', '"', '‘', '’', '「', '」'])
        && !has(
            text,
            "他说 她说 他们说 你说 任务写 朋友说 队友说 聊天里 假如 如果 假设 屏幕 画面里 密码 账号 住址 身份证 手机号 验证码 密钥 token APIKey",
        )
}
fn angle(text: &str) -> &'static str {
    for (key, words) in [
        ("故事背景", "故事 剧情 背景 来历 为什么 身世"),
        ("路线", "怎么去 怎么走 哪儿 哪里 在哪 路线"),
        ("材料和制作", "怎么做 配方 需要哪些 材料 制作"),
        ("任务进度", "进度 还差 交任务 怎么交 接任务"),
        ("装备选择", "属性 穿哪 装备 换哪"),
        ("组队与分工", "组队 队友 职责 坦克 治疗"),
        ("战斗方法", "打法 怎么打 打不过 技巧"),
        ("获取途径", "怎么拿 怎么获得 哪里出 怎么学 去哪学"),
    ] {
        if has(text, words) {
            return key;
        }
    }
    ""
}

fn track(
    db: &Connection,
    scope: &Scope,
    raw: &str,
    state: &str,
    question: &str,
    seen: &mut BTreeSet<String>,
) -> Result<()> {
    if !safe_subject(question) {
        return Ok(());
    }
    let label = if raw.is_empty() {
        // "别再聊这个" immediately after a delivered opening refers to
        // that opening. A mere acknowledgement never creates a preference.
        // The marker expires as a referent after the very next player turn.
        db.query_row(
            "SELECT label FROM (
                SELECT substr(t.slot,4) AS label,t.updated,t.id,1 AS opening FROM player_memory t
                  WHERE t.scope=?1 AND t.kind='topic' AND t.slot LIKE '闲聊·%'
                  AND unixepoch()-t.updated BETWEEN 0 AND 180
                  AND NOT EXISTS(SELECT 1 FROM player_memory p WHERE p.scope=t.scope
                                 AND p.kind='turn' AND p.id>t.id)
                UNION ALL
                SELECT label,updated,id,0 FROM player_subjects WHERE scope=?1 AND state<>'closed'
                  AND updated>=unixepoch()-2592000
                UNION ALL
                SELECT slot,updated,id,0 FROM player_memory WHERE scope=?1 AND kind='inferred.thread'
                  AND updated>=unixepoch()-1209600 AND json_extract(value,'$.item.text')<>''
                  AND NOT EXISTS (SELECT 1 FROM player_subjects s WHERE s.scope=?1 AND s.label=slot)
             ) ORDER BY opening DESC,updated DESC,id DESC LIMIT 1",
            [&scope.0],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_default()
    } else {
        let names = knowledge::mentions(&scope.1, raw);
        if names.len() == 1 {
            names[0].clone()
        } else {
            short(raw, 36)
        }
    };
    if label.chars().count() < 2
        || matches!(
            label.as_str(),
            "这个话题"
                | "同一件事"
                | "什么"
                | "别的"
                | "下一步"
                | "其他的"
                | "点别的"
                | "点什么"
                | "点啥"
                | "上次的"
                | "接着说"
        )
        || (!seen.insert(label.clone()) && state == "active")
    {
        return Ok(());
    }
    let mut hash = DefaultHasher::new();
    question
        .chars()
        .filter(|c| c.is_alphanumeric())
        .for_each(|c| c.hash(&mut hash));
    let signature = hash.finish() as i64;
    let intent = angle(question);
    let reopen = has(question, "继续聊 想聊 重新聊 可以再聊 咱们聊 再说说 还是聊");
    // Only distinct player utterances count. An explicit stop survives casual
    // mentions and implicit game-pack matches. A direct request can reopen it.
    db.execute(
        "INSERT INTO player_subjects(scope,label,state,angle,mentions,signature)
        VALUES(?1,?2,?3,?4,1,?5)
        ON CONFLICT(scope,label) DO UPDATE SET
          id=(SELECT coalesce(max(id),0)+1 FROM player_subjects),
          mentions=CASE WHEN updated<unixepoch()-2592000 THEN 1
                    ELSE min(99,mentions+(signature<>excluded.signature)) END,
          angle=CASE WHEN excluded.angle='' THEN angle ELSE excluded.angle END,
          signature=excluded.signature,state=excluded.state,updated=unixepoch(),
          spoken=CASE WHEN excluded.state='later' THEN 0 ELSE spoken END
        WHERE state<>'closed' OR ?6 OR excluded.state<>'active' OR updated<unixepoch()-2592000",
        params![scope.0, label, state, intent, signature, reopen],
    )?;
    Ok(())
}

fn mark_spoken(db: &Connection, scope: &Scope, text: &str) -> Result<()> {
    db.execute(
        "UPDATE player_subjects SET spoken=unixepoch() WHERE scope=?1
        AND state<>'closed' AND instr(?2,label)>0",
        params![scope.0, text],
    )?;
    insights::mark(db, scope, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player() -> Scope {
        Scope::new("wow-forever", "湖畔 小鹿", "model-a")
    }

    #[test]
    fn separate_games_players_and_destinations_and_forget_everything() -> Result<()> {
        let memory = Memory::in_memory()?;
        let scope = player();
        memory.record_turn(&scope, "我喜欢单人练级，我打算去西部荒野。", "好。")?;
        memory.note_topic(&scope, "单拉")?;
        for other in [
            Scope::new("other", "湖畔 小鹿", "model-a"),
            Scope::new("wow-forever", "小鹿", "model-a"),
            Scope::new("wow-forever", "湖畔 小鹿", "model-b"),
        ] {
            assert!(memory.context(&other, "刚才")?.is_empty());
            assert!(!memory.has_recent_topic(&other, "单拉", 60)?);
        }
        assert_ne!(Scope::new("a|b", "c", "d"), Scope::new("a", "b|c", "d"));
        let summary = memory.preference_context(&scope)?;
        assert!(summary.contains("单人练级") && summary.contains("西部荒野"));
        assert!(summary.contains("单拉") && !summary.contains("好。"));
        memory.clear()?;
        assert!(memory.context(&scope, "刚才")?.is_empty());
        assert!(!memory.has_recent_topic(&scope, "单拉", 60)?);
        Ok(())
    }

    #[test]
    fn never_promote_assistant_guesses_quoted_text_or_incomplete_turns() -> Result<()> {
        let memory = Memory::in_memory()?;
        let scope = player();
        for question in [
            "任务写着我准备去副本",
            "他说，“我喜欢组队”",
            "如果我喜欢单刷，我打算去哪里？",
            "我喜欢用匕首吗？",
            "什么职业",
        ] {
            memory.record_turn(&scope, question, "我喜欢组队。我准备去副本。")?;
        }
        memory.record_turn(&scope, "我更喜欢单练", "")?;
        assert!(memory.preference_context(&scope)?.is_empty());
        memory.record_turn(&scope, "别总说等级、职业和打怪建议了。", "知道了")?;
        let summary = memory.preference_context(&scope)?;
        for slot in ["等级提醒", "职业提醒", "战斗建议"] {
            assert!(summary.contains(slot));
        }
        assert!(!summary.contains("组队"));
        Ok(())
    }

    #[test]
    fn proactive_context_contains_topics_and_plans_without_the_raw_exchange() -> Result<()> {
        let memory = Memory::in_memory()?;
        let scope = player();
        memory.record_turn(
            &scope,
            "我想去赤脊山，怎么练级？",
            "你是34级，附近先找落单的怪。",
        )?;
        memory.record_turn(&scope, "换个话题吧", "单拉更稳。")?;
        assert!(memory.has_recent_topic(&scope, "单拉练级", 600)?);
        let summary = memory.preference_context(&scope)?;
        assert!(summary.contains("角色与等级") && summary.contains("赤脊山"));
        assert_eq!(summary.matches("单拉练级").count(), 1);
        assert!(
            !summary.contains("附近") && !summary.contains("怎么练级") && !summary.contains("更稳")
        );
        Ok(())
    }

    #[test]
    fn facts_replace_earlier_values_and_goals_expire() -> Result<()> {
        let memory = Memory::in_memory()?;
        let scope = player();
        memory.record_turn(&scope, "我喜欢组队，我想先去湖畔镇", "行")?;
        memory.record_turn(&scope, "我更喜欢单刷。我准备去闪金镇。", "嗯")?;
        let summary = memory.preference_context(&scope)?;
        assert!(summary.contains("更喜欢单刷") && !summary.contains("我喜欢组队"));
        assert!(summary.contains("闪金镇") && !summary.contains("湖畔镇"));
        memory.record_turn(&scope, "我改主意了。", "好")?;
        assert!(!memory.preference_context(&scope)?.contains("计划"));
        memory.record_turn(&scope, "我打算回城", "嗯")?;
        memory.note_topic(&scope, "城里")?;
        assert!(memory.has_recent_topic(&scope, "城里", 60)?);
        memory
            .0
            .execute("UPDATE player_memory SET updated=unixepoch()-90000", [])?;
        let summary = memory.context(&scope, "刚才")?;
        assert!(summary.contains("单刷"));
        assert!(
            !summary.contains("计划") && !summary.contains("城里") && !summary.contains("问答")
        );
        assert!(!memory.has_recent_topic(&scope, "城里", 60)?);
        Ok(())
    }

    #[test]
    fn bounded_turns_deduplicate_and_retrieve_relevant_older_excerpt() -> Result<()> {
        let memory = Memory::in_memory()?;
        let scope = player();
        for i in 0..10 {
            memory.record_turn(&scope, &format!("问题{i}"), &format!("回答{i}"))?;
        }
        memory.record_turn(&scope, "问题9", "更新的回答")?;
        let recent = memory.context(&scope, "刚才")?;
        assert!(recent.contains("更新的回答") && recent.contains("回答8"));
        assert!(!recent.contains("回答9") && !recent.contains("回答7"));
        memory.record_turn(&scope, "黑石勇士在哪", "北面")?;
        memory.record_turn(&scope, "爪子是什么", "物品")?;
        let result = memory.context(&scope, "再说说黑石勇士")?;
        assert!(result.contains("北面") && !result.contains("物品"));
        for _ in 0..3 {
            memory.note_topic(&scope, "地图")?;
        }
        let count: usize = memory
            .0
            .query_row("SELECT count(*) FROM player_memory", [], |r| r.get(0))?;
        assert_eq!(count, 7);
        Ok(())
    }

    #[test]
    fn parallel_goals_follow_progress_and_finish_independently() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = player();
        db.record_turn(&role, "我的长期目标是攒钱买马，我今晚想去赤脊山。", "好。")?;
        db.record_turn(&role, "我已经攒了90金。", "快了。")?;
        let book = db.notebook(&role, None)?;
        assert_eq!(book.fact("长期进展"), Some("我已经攒了90金"));
        assert_eq!(book.fact("当前进展"), None);
        assert!(book.on_arrival("赤脊山").is_some());
        db.record_turn(&role, "我改主意了，我准备去湖畔镇。", "好。")?;
        let book = db.notebook(&role, None)?;
        assert!(book.on_arrival("赤脊山").unwrap().contains("湖畔镇"));
        db.record_turn(&role, "我完成了。", "好。")?;
        let book = db.notebook(&role, None)?;
        assert_eq!(book.fact("计划"), None);
        assert!(book.fact("长期目标").unwrap().contains("攒钱"));
        assert!(!book.context("", &[]).contains("湖畔镇"));
        assert!(
            book.context("还记得我做过什么吗？", &[])
                .contains("已完成的目标")
        );
        db.0.execute("UPDATE player_memory SET updated=unixepoch()-90000", [])?;
        assert!(db.preference_context(&role)?.contains("攒钱"));
        db.0.execute("UPDATE player_memory SET updated=unixepoch()-2592001", [])?;
        assert!(db.preference_context(&role)?.is_empty());
        Ok(())
    }

    #[test]
    fn deferred_subject_survives_excerpt_eviction_and_respects_stop_and_scene() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(&scope, "回头再聊湖畔镇的故事。", "行。")?;
        for i in 0..9 {
            db.record_turn(&scope, &format!("问题{i}"), "新答复")?;
        }
        let book = db.notebook(&scope, None)?;
        assert!(!book.context("", &["赤脊山"]).contains("湖畔镇"));
        let context = book.context("上次没聊完的接着说。", &[]);
        let info: serde_json::Value = serde_json::from_str(&context)?;
        assert_eq!(info["可续话题"]["主题"], "湖畔镇");
        assert_eq!(info["可续话题"]["上次侧重"], "故事背景");
        assert!(!context.contains("回头再聊"));
        db.0.execute("UPDATE player_subjects SET updated=unixepoch()-720", [])?;
        let book = db.notebook(&scope, None)?;
        assert!(book.on_arrival("西部荒野").is_none());
        assert!(book.on_arrival("赤脊山").unwrap().contains("湖畔镇"));
        db.delivered(&scope, "湖畔镇有飞行点。")?;
        assert!(db.notebook(&scope, None)?.on_arrival("赤脊山").is_none());
        db.record_turn(&scope, "别再聊湖畔镇了。", "换个话题。")?;
        let book = db.notebook(&scope, None)?;
        assert!(book.blocks("我们再去湖畔镇吧。"));
        assert!(
            !book
                .context("上次没聊完的接着说。", &[])
                .contains("可续话题")
        );
        db.record_turn(&scope, "继续聊湖畔镇吧。", "走起。")?;
        assert!(!db.notebook(&scope, None)?.blocks("湖畔镇"));
        Ok(())
    }

    #[test]
    fn repeated_subject_is_not_a_preference_and_replayed_questions_do_not_inflate_it() -> Result<()>
    {
        let db = Memory::in_memory()?;
        let scope = player();
        for _ in 0..3 {
            db.record_turn(&scope, "死亡矿井在哪？", "在月溪镇。")?;
        }
        let context = db.context(&scope, "接着说")?;
        let first: serde_json::Value = serde_json::from_str(&context)?;
        assert_eq!(first["可续话题"]["多次提到"], false);
        db.record_turn(&scope, "死亡矿井的故事是什么？", "和迪菲亚兄弟会有关。")?;
        let second: serde_json::Value = serde_json::from_str(&db.context(&scope, "继续")?)?;
        assert_eq!(second["可续话题"]["多次提到"], true);
        assert_eq!(second["可续话题"]["上次侧重"], "故事背景");
        assert!(second["玩家明确表达"].is_null());
        assert!(!db.context(&scope, "盾击的冷却时间？")?.contains("死亡矿井"));
        Ok(())
    }

    #[test]
    fn merged_layers_hide_retracted_facts_and_forget_only_one_scope() -> Result<()> {
        let saved = Memory::in_memory()?;
        let session = Memory::in_memory()?;
        let role = player();
        let other = Scope::new("wow-forever", "另一角色", "model-a");
        for db in [&session, &saved] {
            db.record_turn(&role, "我喜欢钓鱼，我喜欢看剧情。", "好。")?;
            db.record_turn(&role, "我喜欢单刷，今晚想去闪金镇。", "嗯。")?;
        }
        saved.record_turn(&other, "我喜欢组队，回头再聊黑海岸。", "好。")?;
        session.record_turn(&role, "忘掉我喜欢钓鱼。", "好。")?;
        session.record_turn(&role, "我更喜欢组队，我改主意了。", "行。")?;
        let merged = session.notebook(&role, Some(&saved))?;
        let text = merged.context("", &[]);
        assert!(
            !text.contains("单刷") && !text.contains("闪金镇") && !text.contains("钓鱼"),
            "{text}"
        );
        assert_eq!(text.matches("我喜欢看剧情").count(), 1);
        assert!(text.contains("更喜欢组队"));
        saved.forget(&role)?;
        assert!(saved.context(&role, "刚才")?.is_empty());
        assert!(saved.context(&other, "上次没聊完")?.contains("黑海岸"));
        saved.clear()?;
        assert!(saved.context(&other, "上次没聊完")?.is_empty());
        Ok(())
    }

    #[test]
    fn opt_in_store_survives_reopen_and_clear() -> Result<()> {
        let path = std::env::temp_dir().join(format!(
            "xideng-memory-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let scope = player();
        Memory::open(&path)?.record_turn(&scope, "我喜欢探索地图", "好")?;
        let memory = Memory::open(&path)?;
        assert!(memory.preference_context(&scope)?.contains("探索地图"));
        memory.clear()?;
        drop(memory);
        assert!(Memory::open(&path)?.context(&scope, "刚才")?.is_empty());
        std::fs::remove_file(path)?;
        Ok(())
    }
}
