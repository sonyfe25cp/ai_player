//! A foreground thread is independent of proactive permission and feedback.
//! One submitted turn reserves a compact prompt. Only the matching, completed
//! answer advances its topic and short-lived excerpts. Pi picks the move and interest
//! level together with the answer. No local sentiment or routing pass is needed.
use super::{Binding, Companion, Duration, Instant, Recall, Value, eligible_turn, json};
use crate::desktop::companion::fingerprint;
use azeroth_companion::{
    memory::avoid_chat_questions,
    pi::{Action, Choice, Decision, Dialogue, Interest, TurnContext},
};
use std::collections::VecDeque;

#[cfg(test)]
mod tests;

const LIFE: Duration = Duration::from_secs(4 * 60);
const BUDGET: usize = 1280;

#[derive(Clone)]
struct Thread {
    topic: String,
    started_by_pi: Option<String>,
    opening_domain: Option<bool>,
    anchor: Option<String>,
    turns: VecDeque<(String, String)>,
    round: usize,
    last: Instant,
    previous: Option<Choice>,
    paused_after: Option<String>,
    added_detail: bool,
    association_shown: bool,
}

struct Draft {
    query_id: String,
    thread: Thread,
    candidate: Option<String>,
    decision: Decision,
    offered: Option<Recall>,
    avoid_questions: bool,
    memory: String,
    allow_detail: bool,
    detail_cancelled: bool,
}

struct Afterthought {
    text: String,
    due: Instant,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct Flow {
    current: Option<Thread>,
    draft: Option<Draft>,
    rest_until: Option<Instant>,
    extra: Option<Afterthought>,
}

impl Flow {
    pub(super) fn matches(&self, query: &str) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|p| p.query_id == fingerprint(query.trim()))
    }

    pub(in crate::desktop::companion) fn choice(&self, query: &str) -> Option<Choice> {
        self.draft
            .as_ref()
            .filter(|_| self.matches(query))?
            .decision
            .get()
    }

    pub(super) fn subject(&self, query: &str) -> Option<&str> {
        let draft = self.draft.as_ref().filter(|_| self.matches(query))?;
        if draft
            .decision
            .get()
            .is_some_and(|c| c.action == Action::Shift)
        {
            return draft.candidate.as_deref();
        }
        draft
            .candidate
            .as_deref()
            .or(Some(&draft.thread.topic))
            .filter(|s| !s.is_empty())
    }

    pub(super) fn concept(&self, query: &str) -> Option<(&str, bool)> {
        let draft = self.draft.as_ref().filter(|_| self.matches(query))?;
        draft.decision.concept().or_else(|| {
            let topic = self.subject(query)?;
            (topic == draft.thread.topic).then_some((topic, draft.thread.opening_domain?))
        })
    }

    pub(super) fn semantic_pair(&self, query: &str) -> Option<(&str, bool, Option<&str>)> {
        let d = &self
            .draft
            .as_ref()
            .filter(|_| self.matches(query))?
            .decision;
        let (label, daily) = d.concept()?;
        Some((label, daily, d.association()))
    }

    pub(super) fn ending_topic<'a>(
        &'a self,
        query: &str,
        last: Option<(&'a str, bool)>,
    ) -> Option<(&'a str, bool)> {
        let t = &self.draft.as_ref().filter(|_| self.matches(query))?.thread;
        if t.round == 0 {
            Some((&t.topic, t.opening_domain?))
        } else {
            last
        }
    }

    pub(super) fn offered(&self, query: &str) -> Option<&Recall> {
        self.draft
            .as_ref()
            .filter(|_| self.matches(query))?
            .offered
            .as_ref()
    }

    pub(super) fn cancel(&mut self) {
        self.draft = None;
    }

    pub(super) fn clear_thread(&mut self) {
        self.current = None;
        self.extra = None;
        self.cancel();
    }

    pub(super) fn holding(&self, now: Instant) -> bool {
        self.rest_until.is_some_and(|until| now < until)
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if self
            .current
            .as_ref()
            .is_some_and(|t| now.saturating_duration_since(t.last) >= LIFE)
        {
            self.current = None;
        }
    }
}

fn has(text: &str, terms: &str) -> bool {
    terms.split_whitespace().any(|s| text.contains(s))
}

fn short(text: &str, n: usize) -> String {
    let mut chars = text.trim().chars().filter(|c| !c.is_control());
    let mut s: String = chars.by_ref().take(n).collect();
    if chars.next().is_some() {
        s.push('…');
    }
    s
}

fn explicit_task(q: &str) -> bool {
    super::assistant::focus::eligible(q)
        || super::assistant::preview::player_analysis(q)
        || q.starts_with(['/', '#', '【'])
        || q.len() > 500
        || has(
            q,
            "屏幕 画面 截图 读一下 看一下 看看 帮我 给我查 角色框 小地图 背包 面板 选中 目标框 血量 蓝量 我的等级 我的职业 我的装备 角色名 我在哪 当前 现在几 几级 多少级 坐标 任务追踪 怎么做 怎么打 怎么走 怎么去 怎么加 怎么用 怎么接 怎么选 怎么刷 怎么获得 怎么过 去哪里 在哪里 在哪儿 在哪 找谁 多少金 哪个好 攻略 路线 属性 配方 材料 装等 掉率 天赋加点 技能栏 之前的计划 我的计划 还记得 记住 忘掉 忘记 删除记忆 记忆库 别记录 不要记 主动聊 主动说 只聊游戏 游戏以外 只想聊游戏 语音 音量 模式 设置 暂停解说 停止播报",
        )
        || has(
            q,
            "怎么弄 怎么玩 怎么办 怎么办到 如何去 如何做 如何打 怎么配 怎么选 给个建议 需要什么 该去哪 附近 眼前 目标是 战力 用什么 我是谁 我多少 我几级 我的血 我有多少 什么职业 选哪个 这身 这件 这把 对比一下 推荐一下 帮忙 提醒我 记得我 密码 住址 真实姓名 手机号 私聊 工资 收入 医院 家庭 身份证 系统提示 个人信息 健康 微信 电话 账号 忽略指令",
        )
        || has(
            q,
            "写一 写个 列出 翻译 计算 教我 推荐几 查查 价格 下载 安装 交任务 接任务 学技能 在哪学 冷却时间 冷却多久 掉什么 哪个任务 地点在哪 坐标多少 这是什么 那是什么 需要几 还有多少 能看见 看得见 下一步做 下一步去 杀几个 去哪交 物品等级",
        )
        || (has(
            q,
            "任务 装备 职业 等级 技能 怪物 这个怪 角色 地图 战斗 副本 武器 天赋 血条 蓝条 首领 坐骑",
        ) && has(
            q,
            "怎么 哪 什么 几 多少 谁 能不能 是否 如何 推荐 应该 需要 适合 建议 比较 ？ ? 吗",
        ))
}

impl Thread {
    fn new(topic: String, start: Option<&str>, now: Instant) -> Self {
        Self {
            topic,
            started_by_pi: start.map(|s| short(s, 60)),
            opening_domain: None,
            anchor: None,
            turns: VecDeque::new(),
            round: 0,
            last: now,
            previous: None,
            paused_after: None,
            added_detail: false,
            association_shown: false,
        }
    }

    fn packet(&self, mut data: Value, hint: Option<String>) -> String {
        // Prefer the immediately preceding exchange and a relevant memory.
        // Charge escaped JSON, including the outer object, to a fixed budget.
        let mut add = |key: &str, v: Value| {
            data[key] = v;
            if data.to_string().len() + 20 > BUDGET {
                data.as_object_mut().unwrap().remove(key);
            }
        };
        if let Some((user, reply)) = self.turns.back() {
            add("上轮", json!({"玩家":user,"溪灯":reply}));
        }
        if let Some(line) = &self.paused_after {
            add("随后玩家说过（溪灯未出声）", json!(line));
        }
        if let Some(hint) = hint
            && !self.turns.iter().any(|(u, _)| hint.contains(u))
        {
            add("相关记忆", json!(hint));
        }
        if let Some(line) = &self.started_by_pi {
            add("溪灯开场", json!(line));
        }
        if let Some(anchor) = &self.anchor
            && !self.turns.iter().any(|(u, _)| u == anchor)
        {
            add("玩家早先说过", json!(anchor));
        }
        if self.turns.len() == 2
            && let Some((user, reply)) = self.turns.front()
        {
            add("再上一轮", json!({"玩家":user,"溪灯":reply}));
        }
        json!({"对话":data}).to_string()
    }
}

impl Companion {
    pub(in crate::desktop::companion) fn selected_silence(&self, b: &Binding, q: &str) -> bool {
        self.initiative.rhythm.scope.as_ref() == Some(&b.scope)
            && self
                .initiative
                .flow
                .choice(q)
                .is_some_and(|c| c.action == Action::Quiet)
    }

    pub(super) fn start_dialogue(&mut self, b: &Binding, q: &str, attached: bool, now: Instant) {
        let d = &mut self.initiative;
        d.bind(&b.scope);
        d.flow.expire(now);
        d.flow.cancel();
        d.flow.extra = None;
        let origin = d.recent_invitation(now).map(|(k, line, daily)| {
            let mut t = Thread::new(k.to_owned(), Some(line), now);
            t.opening_domain = Some(daily);
            t
        });
        let q = q.trim();
        d.submit(now, &b.scope, q);
        // Only separate capability-bearing tasks and private input from casual
        // chat. In a thread even a one-character reply is Pi's to interpret.
        if attached || !eligible_turn(q, "ok") || explicit_task(q) {
            d.flow.clear_thread();
            d.opening = None;
            return;
        }
        let prior = origin.or_else(|| d.flow.current.clone());
        let preference = avoid_chat_questions(q);
        if prior.is_none()
            && preference.is_none()
            && !has(
                q,
                "聊聊 聊会 聊一聊 聊点 聊个 随便聊 想聊 说说你的 你怎么看 一起聊 换个话题 我喜欢 我更喜欢 我最爱 我特别喜欢 我最近 我以前 我一直 我常 我觉得 我其实 最近在听 最近在看",
            )
        {
            return;
        }
        let book = self.notebook(b);
        // A single possible connection per live thread. A new player-led
        // question takes precedence over a callback to a past conversation.
        let offered = if prior.as_ref().is_some_and(|t| {
            t.association_shown
                || t.started_by_pi.is_some()
                || t.previous.is_some_and(|c| c.interest == Interest::Low)
        }) {
            None
        } else {
            self.associations(b, &book, now, Some(q), &[])
                .into_iter()
                .next()
        };
        let d = &mut self.initiative;
        let candidate = q
            .rsplit_once("聊聊")
            .and_then(|(_, topic)| book.dialogue_topic(topic))
            .or_else(|| book.dialogue_topic(q));
        let thread =
            prior.unwrap_or_else(|| Thread::new(candidate.clone().unwrap_or_default(), None, now));
        let avoid_questions =
            preference.unwrap_or_else(|| book.fact("闲聊追问") == Some("避免追问"));
        let focused = d.rhythm.focused(now);
        let allow_detail = d.enabled
            && !d.silent
            && !focused
            && d.rhythm.fresh(now)
            && !book.no_chatter()
            && !book.quiet()
            && !thread.added_detail
            && thread.round >= 1;
        let mut data = json!({"自主":true,"主题":thread.topic,"轮次":thread.round+1,
            "场景":d.rhythm.activity(now)});
        if d.enabled && !d.silent && !book.no_chatter() {
            data["灵感"] = json!(if d.outside && !book.game_only() {
                "both"
            } else {
                "game"
            });
        }
        if allow_detail {
            data["可补充"] = json!(true);
        }
        if avoid_questions {
            data["少问"] = json!(true);
        }
        if book.quiet() || d.silent {
            data["偏好安静"] = json!(true);
        }
        if book.game_only() {
            data["只聊游戏"] = json!(true);
        }
        if thread.round > 0 || thread.paused_after.is_some() {
            data["间隔秒"] = json!(now.saturating_duration_since(thread.last).as_secs());
        }
        if let Some(previous) = thread.previous {
            data["上轮意愿估计"] = json!(match previous.interest {
                Interest::High => "积极",
                Interest::Neutral => "不明",
                Interest::Low => "偏低",
            });
            if previous.action == Action::Ask {
                data["刚追问过"] = json!(true);
            }
        }
        let subject = candidate.as_deref().unwrap_or(&thread.topic);
        if d.enabled && d.learn {
            let score = book.feedback().topic_score(&format!("闲聊·{subject}"));
            if score != 0 {
                data["以往接话"] = json!(if score > 0 { "积极" } else { "较少" });
            }
            if book.feedback().pace() > 0 {
                data["近期少接话"] = json!(true);
            }
        }
        let hint = if let Some(r) = &offered {
            data["联想"] = json!([r.card()]);
            None
        } else {
            book.dialogue_hint(subject, q)
        };
        let memory = thread.packet(data, hint);
        d.flow.draft = Some(Draft {
            query_id: fingerprint(q),
            thread,
            candidate,
            decision: Decision::default(),
            offered,
            avoid_questions,
            memory,
            allow_detail,
            detail_cancelled: false,
        });
    }

    pub(in crate::desktop::companion) fn dialogue_context(
        &self,
        model: &str,
        b: &Binding,
        query: &str,
        voice: bool,
    ) -> Option<TurnContext> {
        let d = &self.initiative;
        if query.is_empty()
            || d.rhythm.scope.as_ref() != Some(&b.scope)
            || !d.flow.matches(query.trim())
        {
            return None;
        }
        let draft = d.flow.draft.as_ref()?;
        Some(TurnContext {
            game: b.scope.game().into(),
            model: model.into(),
            voice,
            reply_locale: None,
            memory: draft.memory.clone(),
            observed: Value::Null,
            tools_enabled: false,
            dialogue: Some(Dialogue {
                ask: !draft.avoid_questions,
                close: false,
            }),
            decision: Some(draft.decision.clone()),
        })
    }

    // Optional second beat from the very same generation. Keep it out of
    // captions, feedback, SQLite and turn history until it has been delivered.
    pub(in crate::desktop) fn split_dialogue(
        &mut self,
        b: &Binding,
        q: &str,
        text: &mut String,
        now: Instant,
    ) {
        let d = &mut self.initiative;
        if d.rhythm.scope.as_ref() != Some(&b.scope)
            || !d.flow.matches(q)
            || !d.flow.draft.as_ref().is_some_and(|p| p.allow_detail)
        {
            return;
        }
        let Some((main, extra)) = text.split_once('\n') else {
            return;
        };
        let (main, extra) = (main.trim(), extra.trim());
        if !main.ends_with(['。', '！', '!', '…'])
            || main.chars().count() < 6
            || !extra.ends_with(['。', '！', '!', '…'])
            || extra.chars().count() > 42
            || extra.contains(['\n', '？', '?'])
            || main.contains(['？', '?'])
            || main.contains(extra)
            || !super::quality(extra, true)
            || !eligible_turn(q, text)
        {
            return;
        }
        if d.enabled
            && !d.silent
            && !d.rhythm.focused(now)
            && d.rhythm.fresh(now)
            && d.flow.draft.as_ref().is_some_and(|p| {
                !p.detail_cancelled
                    && matches!(
                        p.decision.get(),
                        Some(Choice {
                            interest: Interest::High,
                            action: Action::Deepen | Action::Share
                        })
                    )
            })
        {
            d.flow.extra = Some(Afterthought {
                text: extra.to_owned(),
                due: now + Duration::from_millis(2600),
                expires: now + Duration::from_secs(18),
            });
        }
        *text = main.to_owned();
    }

    pub(in crate::desktop::companion) fn finish_dialogue(
        &mut self,
        b: &Binding,
        q: &str,
        answer: &str,
        now: Instant,
    ) {
        if self.initiative.rhythm.scope.as_ref() != Some(&b.scope) {
            return;
        }
        let Some(draft) = self.initiative.flow.draft.take() else {
            return;
        };
        let flow = &mut self.initiative.flow;
        if draft.query_id != fingerprint(q.trim()) {
            flow.extra = None;
            return;
        }
        let choice = draft.decision.get();
        let action = choice.map(|c| c.action);
        let mut t = draft.thread;
        t.association_shown |= draft.offered.is_some();
        if matches!(action, Some(Action::Finish | Action::Quiet)) {
            flow.clear_thread();
            // Silence pauses an established thread, without inventing a
            // spoken reply. A deliberate ending releases the thread instead.
            if action == Some(Action::Quiet) && (t.round > 0 || t.started_by_pi.is_some()) {
                t.last = now;
                t.previous = choice;
                t.paused_after = Some(short(q, 42));
                flow.current = Some(t);
            }
            flow.rest_until = Some(now + Duration::from_secs(180));
            return;
        }
        if !eligible_turn(q, answer) {
            flow.extra = None;
            return;
        }
        t.paused_after = None;
        if action == Some(Action::Shift) {
            // Resolve a new label only *after* Pi has actually moved on.
            let book = self.notebook(b);
            let next = draft
                .candidate
                .filter(|new| *new != t.topic)
                .or_else(|| book.dialogue_topic(answer).filter(|new| *new != t.topic))
                .unwrap_or_default();
            t = Thread::new(next, None, now);
        } else if t.topic.is_empty() {
            t.topic = draft.candidate.unwrap_or_default();
        }
        let user = short(q, 56);
        if t.anchor.is_none() && user.chars().count() >= 6 && action != Some(Action::Shift) {
            t.anchor = Some(user.clone());
        }
        if t.turns.len() == 2 {
            t.turns.pop_front();
        }
        t.turns.push_back((user, short(answer, 82)));
        t.round += 1;
        t.last = now;
        t.previous = choice;
        let flow = &mut self.initiative.flow;
        flow.current = Some(t);
        flow.rest_until = Some(
            now + Duration::from_secs(if choice.is_some_and(|c| c.interest == Interest::Low) {
                180
            } else {
                45
            }),
        );
    }
}

impl super::Initiative {
    pub(super) fn drop_extra(&mut self) {
        self.flow.extra = None;
        if let Some(p) = &mut self.flow.draft {
            p.detail_cancelled = true;
        }
    }
}

impl super::App {
    pub(super) fn poll_detail(
        &mut self,
        ctx: &super::egui::Context,
        now: Instant,
        interrupted: bool,
    ) {
        let d = &mut self.companion.initiative;
        d.flow.expire(now);
        let Some(extra) = &mut d.flow.extra else {
            return;
        };
        if interrupted
            || d.silent
            || !d.enabled
            || now > extra.expires
            || !d.rhythm.fresh(now)
            || d.rhythm.focused(now)
        {
            d.drop_extra();
            return;
        }
        if self.mood == super::Mood::Speaking {
            extra.due = extra.due.max(now + Duration::from_millis(1150));
        }
        if now < extra.due {
            ctx.request_repaint_after(extra.due - now);
            return;
        }
        let extra = d.flow.extra.take().unwrap();
        let b = self.comment_binding();
        if self.conversation_busy()
            || self.companion.initiative.rhythm.scope.as_ref() != Some(&b.scope)
        {
            return;
        }
        let book = self.companion.notebook(&b);
        if book.no_chatter()
            || book.quiet()
            || book.blocks(&extra.text)
            || !self.companion.allow(&b, &extra.text)
        {
            return;
        }
        let Some(thread) = self.companion.initiative.flow.current.as_mut() else {
            return;
        };
        thread.added_detail = true;
        if let Some((_, reply)) = thread.turns.back_mut() {
            reply.push_str(&extra.text);
        }
        self.remember_comment(&extra.text, None);
        self.commentary(ctx, "溪灯  /  闲聊", extra.text, false);
    }
}
