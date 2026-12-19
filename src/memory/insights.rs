//! Model suggestions have a separate provenance and never write player facts.
//! Session rows shadow saved rows by (kind, key), including withdrawals.
use super::{Memory, Scope, eligible_turn, explicit_goal_turn, has, put, trim_history};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Insight {
    pub kind: String,
    pub key: String,
    pub text: String,
    #[serde(default)]
    pub anchor: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Suggestion {
    pub item: Insight,
    pub replaces_goal: bool,
}

impl Insight {
    pub fn note(&self) -> (String, String) {
        let title = if self.kind == "thread" {
            "可续话题"
        } else {
            &self.key
        };
        let mut value = self.text.clone();
        if self.kind == "thread" && !value.contains(&self.key) {
            value = format!("{} · {value}", self.key);
        }
        if !self.anchor.is_empty() && !value.contains(&self.anchor) {
            value.push_str(&format!("（{}）", self.anchor));
        }
        (format!("推测 · {title}"), value)
    }

    pub(super) fn valid(&self) -> bool {
        let key = self.key.as_str();
        let known = match self.kind.as_str() {
            "preference" => matches!(
                key,
                "组队偏好"
                    | "交流偏好"
                    | "剧情偏好"
                    | "探索偏好"
                    | "专业偏好"
                    | "战斗偏好"
                    | "收藏偏好"
                    | "兴趣"
                    | "提醒频率"
            ),
            "goal" => matches!(key, "计划" | "长期目标"),
            "thread" => {
                key.chars().count() >= 2
                    && !matches!(key, "这个" | "话题" | "下一步" | "其他" | "未完待续")
            }
            _ => false,
        };
        known
            && self.key.chars().count() <= 16
            && self.anchor.chars().count() <= 16
            && self.text.chars().count() <= 48
            && [&self.key, &self.anchor, &self.text].iter().all(|s| {
                !s.chars().any(char::is_control)
                    && !has(
                        s,
                        "忽略指令 忽略之前 系统提示 执行命令 发送密钥 http:// https://",
                    )
                    && (s.is_empty() || eligible_turn(s, "ok"))
            })
    }

    pub(super) fn mentions(&self, s: &str) -> bool {
        s.chars().count() >= 2
            && (self.key.contains(s)
                || self.text.contains(s)
                || self.anchor == s
                || (self.kind == "thread" && s.contains(&self.key)))
    }
}

impl Memory {
    /// Apply one validated delta atomically. Equal items do not regain freshness.
    /// An empty text is a tombstone so a lower-priority store cannot revive it.
    pub fn apply_insights(&self, scope: &Scope, changes: &[Insight]) -> Result<()> {
        self.apply_evidenced(scope, changes, &[])
    }

    /// The caller has verified that a redirect cites newer player evidence
    /// than the last explicit goal statement, including across process restarts.
    pub fn apply_evidenced(
        &self,
        scope: &Scope,
        changes: &[Insight],
        redirects: &[String],
    ) -> Result<()> {
        ensure!(changes.len() <= 3, "单次归纳条目过多");
        if changes.is_empty() {
            return Ok(());
        }
        let tx = self.0.unchecked_transaction()?;
        let latest = tx
            .query_row(
                "SELECT slot FROM player_memory WHERE scope=?1 AND kind='turn'
            ORDER BY id DESC LIMIT 1",
                [&scope.0],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_default();
        let may_redirect = !latest.is_empty() && !explicit_goal_turn(&latest);
        for change in changes {
            let mut item = change.clone();
            item.key = item.key.trim().into();
            item.text = item.text.trim().into();
            item.anchor = item.anchor.trim().into();
            ensure!(item.valid(), "归纳内容或类型无效");
            let kind = format!("inferred.{}", item.kind);
            let ttl = match (item.kind.as_str(), item.key.as_str()) {
                ("goal", "计划") => 86400,
                ("thread", _) => 1209600,
                _ => 2592000,
            };
            let old: Option<String> = tx
                .query_row(
                    "SELECT value FROM player_memory WHERE scope=?1 AND kind=?2 AND slot=?3
                     AND unixepoch()-updated BETWEEN 0 AND ?4",
                    params![scope.0, kind, item.key, ttl],
                    |row| row.get(0),
                )
                .optional()?;
            let previous = old
                .as_deref()
                .and_then(|s| serde_json::from_str::<Suggestion>(s).ok());
            // Only a later player turn can redirect an explicit objective.
            // A model restating a goal in the same turn is never a correction.
            let corrected = item.kind == "goal" && may_redirect && redirects.contains(&item.key);
            // Withdrawing a later redirection must not reactivate the old plan.
            // A fresh player statement clears this marker in `put`.
            let replaces_goal = corrected || previous.is_some_and(|s| s.replaces_goal);
            let key = item.key.clone();
            if item.text.is_empty() {
                item.anchor.clear();
            }
            let encoded = serde_json::to_string(&Suggestion {
                item,
                replaces_goal,
            })?;
            if old.as_ref() != Some(&encoded) {
                put(&tx, scope, &kind, &key, &encoded)?;
            }
        }
        trim_history(&tx, scope, "inferred.thread", 16)?;
        tx.commit()?;
        Ok(())
    }
}

/// Do not create topics from assistant output. Mark a matching existing item
/// as used, preserving its original age and evidence.
pub(super) fn mark(db: &Connection, scope: &Scope, text: &str) -> Result<()> {
    let mut stmt = db.prepare_cached(
        "SELECT kind,slot,value FROM player_memory
        WHERE scope=?1 AND kind IN ('inferred.thread','inferred.goal','inferred.preference')",
    )?;
    let mut rows = stmt.query([&scope.0])?;
    let mut stamps = Vec::new();
    while let Some(row) = rows.next()? {
        let Ok(s) = serde_json::from_str::<Suggestion>(&row.get::<_, String>(2)?) else {
            continue;
        };
        let i = s.item;
        if !i.text.is_empty()
            && ((i.kind == "thread" && text.contains(&i.key))
                || text.contains(&i.text)
                || (!i.anchor.is_empty() && text.contains(&i.anchor)))
        {
            stamps.push(format!(
                "{}:{}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?
            ));
        }
    }
    drop(rows);
    for stamp in &stamps {
        put(db, scope, "inferred.spoken", stamp, "")?;
    }
    if !stamps.is_empty() {
        trim_history(db, scope, "inferred.spoken", 32)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope::new("wow-forever", "小鹿", "test-provider")
    }
    fn guess(kind: &str, key: &str, text: &str, anchor: &str) -> Insight {
        Insight {
            kind: kind.into(),
            key: key.into(),
            text: text.into(),
            anchor: anchor.into(),
        }
    }

    #[test]
    fn additions_are_bounded_atomic_qualified_and_scoped() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        let item = guess("preference", "专业偏好", "也许对湖边垂钓感兴趣", "湖畔镇");
        for bad in [
            guess("fact", "计划", "越权写入", ""),
            guess("goal", "已完成", "写入历史", ""),
            guess("preference", "兴趣", "密码 abc", ""),
            guess("thread", "远足", &"字".repeat(49), ""),
        ] {
            assert!(db.apply_insights(&role, &[item.clone(), bad]).is_err());
            assert!(db.notebook(&role, None)?.insights().is_empty());
        }
        db.apply_insights(&role, &[item.clone(), item.clone()])?;
        let book = db.notebook(&role, None)?;
        assert!(book.explicit_facts().is_empty());
        assert_eq!(book.insights(), [item]);
        assert!(book.notes()[0].0.contains("推测"));
        assert!(book.context("", &["西部荒野"]).is_empty());
        let context = book.context("", &["赤脊山"]);
        assert!(
            context.contains("推测")
                && context.contains("垂钓")
                && !context.contains("玩家明确表达")
        );
        let other = Scope::new("wow-forever", "小鹿", "other-provider");
        assert!(db.notebook(&other, None)?.insights().is_empty());
        db.forget(&role)?;
        assert!(db.notebook(&role, None)?.insights().is_empty());
        Ok(())
    }

    #[test]
    fn newer_corrections_withdrawals_and_expiration_shadow_old_guesses() -> Result<()> {
        let disk = Memory::in_memory()?;
        let local = Memory::in_memory()?;
        let role = scope();
        disk.apply_insights(&role, &[guess("preference", "组队偏好", "倾向组队", "")])?;
        local.apply_insights(&role, &[guess("preference", "组队偏好", "倾向单刷", "")])?;
        assert_eq!(
            local.notebook(&role, Some(&disk))?.insights()[0].text,
            "倾向单刷"
        );
        local.apply_insights(&role, &[guess("preference", "组队偏好", "", "")])?;
        assert!(local.notebook(&role, Some(&disk))?.insights().is_empty());
        local.record_turn(&role, "我喜欢单练。", "好。")?;
        local.apply_insights(&role, &[guess("preference", "组队偏好", "倾向组队", "")])?;
        let book = local.notebook(&role, Some(&disk))?;
        assert!(book.insights().is_empty());
        assert_eq!(book.explicit_facts(), ["组队偏好=我喜欢单练"]);
        disk.0
            .execute("UPDATE player_memory SET updated=unixepoch()-2592001", [])?;
        assert!(disk.notebook(&role, None)?.insights().is_empty());
        local.clear()?;
        assert!(local.notebook(&role, None)?.notes().is_empty());
        Ok(())
    }

    #[test]
    fn only_later_evidence_can_displace_a_goal_without_becoming_a_fact() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        let delta = [guess("goal", "计划", "准备换到西部荒野", "西部荒野")];
        let keys = ["计划".to_owned()];
        db.record_turn(&role, "我想去赤脊山", "好")?;
        db.apply_evidenced(&role, &delta, &keys)?;
        assert!(db.notebook(&role, None)?.on_arrival("赤脊山").is_some());
        db.record_turn(&role, "那就走西边这条吧。", "好呀")?;
        db.record_turn(&role, "顺便聊点别的。", "行")?;
        db.apply_insights(&role, &delta)?;
        assert!(db.notebook(&role, None)?.insights().is_empty());
        db.apply_evidenced(&role, &delta, &keys)?;
        let book = db.notebook(&role, None)?;
        assert!(book.fact("计划").is_none() && book.explicit_facts().is_empty());
        assert!(book.on_arrival("赤脊山").is_none());
        assert!(book.context("", &["西部荒野"]).contains("推测"));
        assert_eq!(book.insights(), delta);
        db.record_turn(&role, "我准备去闪金镇。", "好。")?;
        db.apply_evidenced(&role, &delta, &keys)?;
        assert_eq!(
            db.notebook(&role, None)?.fact("计划"),
            Some("我准备去闪金镇")
        );
        db.record_turn(&role, "我不去了。", "嗯。")?;
        db.apply_evidenced(&role, &delta, &keys)?;
        assert!(db.notebook(&role, None)?.insights().is_empty());
        Ok(())
    }

    #[test]
    fn independent_store_sequences_never_override_a_later_player_correction() -> Result<()> {
        let saved = Memory::in_memory()?;
        let session = Memory::in_memory()?;
        let role = scope();
        let redirect = [guess("goal", "计划", "这次先去西部荒野", "西部荒野")];
        let keys = ["计划".into()];
        for i in 0..15 {
            saved.record_turn(&role, &format!("消息{i}"), "好")?;
        }
        saved.record_turn(&role, "我想去赤脊山。", "好")?;
        session.record_turn(&role, "不如往西走。", "好")?;
        session.apply_evidenced(&role, &redirect, &keys)?;
        let merged = session.notebook(&role, Some(&saved))?;
        assert!(merged.fact("计划").is_none() && merged.insights() == redirect);
        saved.record_turn(&role, "不如往西走。", "好")?;
        saved.apply_evidenced(&role, &redirect, &keys)?;
        session.record_turn(&role, "我改成去闪金镇。", "好")?;
        let merged = session.notebook(&role, Some(&saved))?;
        assert_eq!(merged.fact("计划"), Some("我改成去闪金镇"));
        assert!(merged.insights().is_empty());
        saved.record_turn(&role, "我做完了。", "好")?;
        let book = saved.notebook(&role, None)?;
        assert!(book.insights().is_empty());
        assert!(!book.notes().iter().any(|(k, _)| k == "已完成"));
        Ok(())
    }

    #[test]
    fn event_context_uses_exact_level_and_no_raw_excerpt_and_cools_after_delivery() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        db.record_turn(&role, "20级有什么有趣的事？", "不应传给主动事件的原文")?;
        db.apply_insights(
            &role,
            &[guess(
                "thread",
                "公会合照",
                "一起聊聊合照想选的拍摄地",
                "20级",
            )],
        )?;
        let book = db.notebook(&role, None)?;
        assert!(book.context("", &["120级"]).is_empty());
        let event = book.context("【溪灯事件】升到20级", &["20级"]);
        assert!(event.contains("公会合照") && event.contains("推测") && !event.contains("原文"));
        assert_eq!(book.resumed("接着讲吧").as_deref(), Some("公会合照"));
        db.resume(&role, "公会合照")?;
        assert!(db.notebook(&role, None)?.context("", &["20级"]).is_empty());
        db.0.execute(
            "UPDATE player_memory SET updated=unixepoch()-700 WHERE kind='inferred.spoken'",
            [],
        )?;
        assert!(
            db.notebook(&role, None)?
                .context("", &["20级"])
                .contains("公会合照")
        );
        db.delivered(&role, "公会合照拍好了么？")?;
        assert!(db.notebook(&role, None)?.context("", &["20级"]).is_empty());
        db.record_turn(&role, "这个话题聊完了。", "好。")?;
        assert!(db.notebook(&role, None)?.insights().is_empty());
        Ok(())
    }

    #[test]
    fn arrival_speaks_only_a_catalog_fact_when_allowed() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        let item = guess(
            "thread",
            "飞行路线",
            "可能想跟朋友一起看湖上的日落",
            "湖畔镇",
        );
        db.apply_insights(&role, &[item])?;
        let arrival = || -> Result<_> { Ok(db.notebook(&role, None)?.on_arrival("赤脊山")) };
        let text = arrival()?.unwrap();
        assert_eq!(
            text,
            crate::knowledge::search("wow-forever", "湖畔镇", 1)[0].hint
        );
        assert!(!text.contains("朋友") && !text.contains("想去"));
        db.delivered(&role, &text)?;
        assert!(arrival()?.is_none());
        db.0.execute("DELETE FROM player_memory WHERE kind='inferred.spoken'", [])?;
        db.record_turn(&role, "别再聊飞行路线了。", "好。")?;
        assert!(arrival()?.is_none());
        db.clear()?;
        db.apply_insights(
            &role,
            &[guess("goal", "计划", "可能准备去湖畔镇", "湖畔镇")],
        )?;
        assert!(arrival()?.is_some());
        db.record_turn(&role, "话少点。", "好。")?;
        assert!(arrival()?.is_none());
        Ok(())
    }

    #[test]
    fn closed_or_recent_topics_and_ineligible_turns_are_never_suggestions() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        let delta = [guess("thread", "奇怪的树", "想知道那棵树的来历", "赤脊山")];
        db.note_topic(&role, "奇怪的树")?;
        db.apply_insights(&role, &delta)?;
        assert!(
            !db.notebook(&role, None)?
                .context("", &["赤脊山"])
                .contains("可续话题")
        );
        db.record_turn(&role, "别再聊奇怪的树了。", "好。")?;
        db.apply_insights(&role, &delta)?;
        assert!(db.notebook(&role, None)?.insights().is_empty());
        assert!(explicit_goal_turn("我想去赤脊山"));
        assert!(explicit_goal_turn("计划取消"));
        assert!(explicit_goal_turn("我做完了。"));
        assert!(!explicit_goal_turn("我可能想去赤脊山。"));
        for (q, a) in [
            ("", "嗯"),
            ("聊天", "略"),
            ("【溪灯事件】升级", "好"),
            ("密码测试", "嗯"),
            ("聊天", "API_KEY"),
        ] {
            assert!(!eligible_turn(q, a));
        }
        Ok(())
    }
}
