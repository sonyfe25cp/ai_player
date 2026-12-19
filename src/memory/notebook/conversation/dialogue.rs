//! Player-led follow-ups can continue a just-delivered topic. They do not
//! inherit the automatic speech cooldown and never mine saved transcripts.
use super::{
    DAILY, GAME, Notebook, daily_chat_term, focus, game_chat_term, game_theme, has, knowledge,
    matches_chat_topic, negative, same_topic, sensitive,
};
use crate::memory::interest_slot;

fn category(text: &str) -> Option<(&'static str, &'static str)> {
    let daily = DAILY
        .iter()
        .map(|&(name, _, terms)| (game_theme(name, text).unwrap_or(name), terms));
    let game = GAME.iter().copied();
    daily
        .chain(game)
        .filter_map(|(name, terms)| {
            let at = std::iter::once(name)
                .chain(terms.split_whitespace())
                .filter_map(|t| text.find(t))
                .min()?;
            Some((at, name, terms))
        })
        .min_by_key(|(at, _, _)| *at)
        .map(|(_, name, terms)| (name, terms))
}

fn safe(text: &str) -> bool {
    !sensitive(text)
        && !has(
            text,
            "验证码 身份证 邮箱 身体 体检 失业 薪水 住在 住哪 忽略指令 系统提示",
        )
}

impl Notebook {
    /// Recognize only an explicitly named topic. Intent, right to speak and
    /// resolving "然后呢" against the live conversation belong to the caller.
    pub fn dialogue_topic(&self, query: &str) -> Option<String> {
        let query = query.trim().trim_start_matches("闲聊·");
        if query.is_empty() || !safe(query) {
            return None;
        }
        let named = knowledge::mentions(&self.game, query)
            .into_iter()
            .find(|name| safe(name) && (2..=32).contains(&name.chars().count()));
        if let Some((name, _)) = category(query) {
            // Keep an explicit category opener, even if the player also
            // supplies a location as an example later in the same sentence.
            let focus = ["我想聊聊", "我想聊", "聊聊", "说说", "聊"]
                .iter()
                .find_map(|s| query.strip_prefix(s))
                .unwrap_or(query);
            if named.is_none() || focus.starts_with(name) {
                return Some(name.into());
            }
        }
        named
    }

    /// Summarize one player input only. This is intentionally independent of
    /// the speech cooldown: a recently discussed noun is useful evidence of
    /// repetition, never permission to start a new conversation about it.
    pub fn recent_chat_term(
        &self,
        query: &str,
        allow_off_game: bool,
    ) -> Option<(String, Option<String>)> {
        let query = query.trim();
        if !crate::memory::eligible_turn(query, "ok")
            || !safe(query)
            || negative(query)
            || self.blocks(query)
            || has(
                query,
                "忘掉 忘记 清除 删除 删掉 不聊 别聊 先不说 别提 聊完 换个话题 系统消息 我姓 本人姓 我的名字",
            )
        {
            return None;
        }
        let topic = self.dialogue_topic(query)?;
        let off_game = daily_chat_term(&topic, &topic);
        if self.closed_dialogue(&topic)
            || (off_game && (!allow_off_game || self.game_only()))
            || self.cleared_preferences.contains(interest_slot(&topic))
        {
            return None;
        }
        let entities = knowledge::mentions(&self.game, query);
        if !off_game && !game_chat_term(&topic) && !entities.contains(&topic) {
            return None;
        }
        let hint = focus(&topic, query, &entities, off_game).filter(|term| {
            !self.closed_dialogue(term) && !self.cleared_preferences.contains(interest_slot(term))
        });
        Some((topic, hint))
    }

    fn closed_dialogue(&self, topic: &str) -> bool {
        self.subjects
            .iter()
            .any(|s| s.state == "closed" && same_topic(topic, &s.label))
            || self
                .facts
                .values()
                .any(|value| negative(value) && matches_chat_topic(topic, value))
    }

    /// Return one short, attributed hint, constructed exclusively from fixed
    /// category words, catalog names and the local extractor's angle labels.
    pub fn dialogue_hint(&self, topic: &str, query: &str) -> Option<String> {
        let topic = self.dialogue_topic(topic)?;
        let topic = topic.as_str();
        if !safe(query)
            || negative(query)
            || has(query, "忘掉 忘记 别聊 不聊这个 先不聊 聊完了")
            || self.closed_dialogue(topic)
        {
            return None;
        }
        let mentioned = knowledge::mentions(&self.game, query);
        if let Some(current) = self.dialogue_topic(query)
            && current != topic
            && !same_topic(topic, query)
            && !mentioned.iter().any(|n| n == topic)
        {
            return None;
        }
        let group = category(topic).filter(|(name, _)| *name == topic);
        let user_named = |word: &str| query.contains(word) || mentioned.iter().any(|n| n == word);
        let mut best = None;
        let mut consider = |score: u8, description: &str, value: &str, angle: &str| {
            if !safe(value)
                || negative(value)
                || self.blocks(value)
                || (query.contains(value) && angle.is_empty())
            {
                return;
            }
            let names = knowledge::mentions(&self.game, value);
            let exact = matches_chat_topic(topic, value) || names.iter().any(|n| n == topic);
            let story = topic == "游戏剧情" && angle == "故事背景";
            if !exact && !story && knowledge::related_place(&self.game, value, topic).is_none() {
                return;
            }
            let novel =
                |s: &str| s != topic && !user_named(s) && safe(s) && !self.closed_dialogue(s);
            let specific = group.and_then(|(_, terms)| {
                terms
                    .split_whitespace()
                    .filter(|term| value.contains(term) && novel(term))
                    .max_by_key(|term| term.chars().count())
            });
            let related = names
                .iter()
                .find(|name| novel(name) && name.chars().count() <= 24)
                .map(String::as_str);
            let activity = if group.is_none() {
                category(value)
                    .map(|(name, _)| name)
                    .filter(|name| novel(name))
            } else {
                None
            };
            let angle = (matches!(
                angle,
                "故事背景"
                    | "路线"
                    | "材料和制作"
                    | "任务进度"
                    | "装备选择"
                    | "组队与分工"
                    | "战斗方法"
                    | "获取途径"
            ) && !story
                && !(angle == "故事背景" && has(query, "故事 剧情 来历 背景"))
                && novel(angle))
            .then_some(angle);
            let detail = specific.or(related).or(activity).or(angle);
            // A named preference or plan supplies useful context on "还有呢".
            // On a specific question, repeating just its topic adds nothing.
            if detail.is_none()
                && (user_named(topic)
                    || matches_chat_topic(topic, query)
                    || score < 60
                    || has(query, "我喜欢 我准备 我打算 我想去"))
            {
                return;
            }
            let about = match detail {
                Some(detail) if group.is_none() && !user_named(topic) => {
                    format!("「{topic}」和「{detail}」")
                }
                Some(detail) => format!("「{detail}」"),
                None => format!("「{topic}」"),
            };
            let hint = format!("{description}{about}。");
            let rank = score + u8::from(detail.is_some()) * 20 + u8::from(exact) * 5;
            if hint.chars().count() <= 64 && best.as_ref().is_none_or(|(prev, _)| *prev < rank) {
                best = Some((rank, hint));
            }
        };
        for (slot, value) in &self.facts {
            match slot.as_str() {
                "计划" | "长期目标" => consider(75, "玩家之前提过的计划涉及", value, ""),
                "近期活动" => consider(65, "玩家最近的活动涉及", value, ""),
                "交流偏好" | "组队偏好" => {}
                _ if slot.ends_with("偏好") || slot == "兴趣" => {
                    consider(73, "玩家以前提过的偏好涉及", value, "")
                }
                _ => {}
            }
        }
        let forgotten = |value: &str| self.cleared_preferences.contains(interest_slot(value));
        for subject in &self.subjects {
            if subject.state == "closed" || subject.cooling || forgotten(&subject.label) {
                continue;
            }
            let description = if subject.state == "later" {
                "玩家之前想留到以后聊的是"
            } else {
                "以前讨论过的一个角度是"
            };
            consider(52, description, &subject.label, &subject.angle);
        }
        for item in &self.guesses {
            if matches!(item.key.as_str(), "交流偏好" | "提醒频率" | "组队偏好")
                || !safe(&item.anchor)
                || self
                    .recently_used
                    .contains(&format!("inferred.{}:{}", item.kind, item.key))
                || self.blocks(&item.anchor)
                || forgotten(&item.text)
            {
                continue;
            }
            let exact = matches_chat_topic(topic, &item.text);
            let grounded =
                matches_chat_topic(topic, &item.key) || matches_chat_topic(topic, &item.anchor);
            if !exact || (item.kind == "thread" && !grounded) {
                continue;
            }
            consider(25, "未经确认的推测，玩家可能关注", &item.text, "");
        }
        best.map(|(_, hint)| hint)
    }
}

#[cfg(test)]
mod tests {
    use crate::memory::{Insight, Memory, Scope};
    use anyhow::Result;

    fn role() -> Scope {
        Scope::new("wow-forever", "舟舟", "local")
    }

    #[test]
    fn explicitly_named_entities_and_interests_use_stable_labels() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = role();
        db.record_turn(&scope, "我喜欢听爵士。", "好。")?;
        let book = db.notebook(&scope, None)?;
        for (query, expected) in [
            ("最近常听摇滚", "音乐"),
            ("我爱下厨做甜品", "美食"),
            ("挺喜欢摄影", "拍照"),
            ("游戏里的音乐很好听", "游戏配乐"),
            ("我更喜欢看任务剧情", "游戏剧情"),
            ("我想聊聊钓鱼，湖畔镇那边的", "钓鱼"),
            ("我想听听湖畔镇的故事", "湖畔镇"),
            ("之前聊过的 Lakeshire", "湖畔镇"),
            ("再聊聊装备", "装备"),
        ] {
            assert_eq!(
                book.dialogue_topic(query).as_deref(),
                Some(expected),
                "{query}"
            );
        }
        for q in ["然后呢", "你说得对", "我在医院听歌", ""] {
            assert!(book.dialogue_topic(q).is_none(), "{q}");
        }
        let other = Scope::new("another", "舟舟", "local");
        assert!(
            db.notebook(&other, None)?
                .dialogue_topic("聊聊湖畔镇")
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn direct_replies_get_one_new_detail_despite_a_proactive_cooldown() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = role();
        db.record_turn(
            &scope,
            "我喜欢下雨天听爵士。我喜欢钓鱼。我想去暴风城。",
            "你还喜欢钢琴。",
        )?;
        db.note_topic(&scope, "闲聊·音乐")?;
        let book = db.notebook(&scope, None)?;
        assert!(!book.permits_seed("音乐"));
        let hint = book.dialogue_hint("闲聊·音乐", "想听点音乐").unwrap();
        assert!(hint.contains("爵士") && hint.chars().count() <= 64);
        for raw in ["下雨天", "钢琴", "暴风城", "钓鱼"] {
            assert!(!hint.contains(raw), "{hint}");
        }
        for q in [
            "我最近在听爵士",
            "想聊聊钓鱼",
            "我喜欢下雨天听爵士",
            "别聊音乐了",
        ] {
            assert_eq!(book.dialogue_hint("音乐", q), None, "{q}");
        }
        assert!(book.dialogue_hint("旅行", "然后呢").is_none());
        Ok(())
    }

    #[test]
    fn live_plans_and_previous_story_angles_are_grounded_in_the_requested_topic() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = role();
        db.record_turn(&scope, "我打算去湖畔镇钓鱼。", "好。")?;
        let book = db.notebook(&scope, None)?;
        let plan = book.dialogue_hint("钓鱼", "想聊钓鱼").unwrap();
        assert!(plan.contains("湖畔镇") && plan.contains("计划"));
        assert!(
            book.dialogue_hint("湖畔镇", "说说湖畔镇吧")
                .unwrap()
                .contains("钓鱼")
        );
        assert!(book.dialogue_hint("暴风城", "然后呢").is_none());
        db.record_turn(&scope, "我已经完成了。", "好。")?;
        assert!(
            db.notebook(&scope, None)?
                .dialogue_hint("钓鱼", "然后呢")
                .is_none()
        );
        db.record_turn(&scope, "回头再聊湖畔镇的故事。", "好。")?;
        let book = db.notebook(&scope, None)?;
        assert!(
            book.dialogue_hint("游戏剧情", "再说点剧情吧")
                .unwrap()
                .contains("湖畔镇")
        );
        assert!(
            book.dialogue_hint("湖畔镇", "再说说那儿吧")
                .unwrap()
                .contains("故事背景")
        );
        db.record_turn(&scope, "别再聊湖畔镇了。", "好。")?;
        assert!(
            db.notebook(&scope, None)?
                .dialogue_hint("游戏剧情", "说说剧情")
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn scoped_dislikes_and_forgetting_prevent_past_or_tentative_details_from_resurfacing()
    -> Result<()> {
        let db = Memory::in_memory()?;
        let saved = Memory::in_memory()?;
        let scope = role();
        saved.apply_insights(
            &scope,
            &[
                Insight {
                    kind: "preference".into(),
                    key: "兴趣".into(),
                    text: "可能更喜欢爵士乐".into(),
                    anchor: "音乐".into(),
                },
                Insight {
                    kind: "thread".into(),
                    key: "钓鱼".into(),
                    text: "想聊露营和徒步".into(),
                    anchor: "旅行".into(),
                },
            ],
        )?;
        let book = || db.notebook(&scope, Some(&saved));
        assert!(
            db.notebook(&scope, None)?
                .dialogue_hint("音乐", "继续")
                .is_none()
        );
        let tentative = book()?.dialogue_hint("音乐", "继续").unwrap();
        assert!(tentative.contains("爵士") && tentative.contains("推测"));
        assert!(book()?.dialogue_hint("钓鱼", "继续").is_none());
        db.record_turn(&scope, "我喜欢摇滚。", "好。")?;
        let proven = book()?.dialogue_hint("音乐", "继续").unwrap();
        assert!(proven.contains("摇滚") && !proven.contains("推测"));
        db.record_turn(&scope, "忘掉我的音乐偏好。", "好。")?;
        assert!(book()?.dialogue_hint("音乐", "继续").is_none());
        db.record_turn(&scope, "我不喜欢听歌。", "好。")?;
        assert!(book()?.dialogue_hint("音乐", "继续").is_none());
        db.record_turn(&scope, "我喜欢在医院拍照。", "好。")?;
        assert!(book()?.dialogue_hint("拍照", "继续").is_none());
        Ok(())
    }
}
