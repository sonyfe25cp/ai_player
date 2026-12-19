//! Decisions use capture time and delivered lines, never frame counts.
//! Repeated samples of a stable scene cannot keep funding new requests.
use super::{ChatMoment, Duration, Instant, Pace, Scope};

pub(super) const HOUR: Duration = Duration::from_secs(3600);
const CHAT_GAP: Duration = Duration::from_secs(180);
// Debounce OCR and fresh interaction. Pi chooses a longer pause when useful.
const SETTLE: Duration = Duration::from_secs(12);
const AFTER_SPEECH: Duration = Duration::from_secs(35);

#[derive(Clone, Copy)]
pub(super) enum Attention {
    Vitals,
    Target,
    Dialog,
}

#[derive(Default)]
pub(super) struct Rhythm {
    pub scope: Option<Scope>,
    pub scene: String,
    changed: Option<Instant>,
    sampled: Option<Instant>,
    focus_until: Option<Instant>,
    pub attention: Option<Attention>,
    last_voice: Option<Instant>,
    last_player: Option<Instant>,
    last_transition: Option<Instant>,
    last_spoken: Option<Instant>,
    pub waiting: bool,
    evidence: std::collections::VecDeque<String>,
    pub visual: Option<(Instant, String)>,
    pub visual_count: usize,
}

fn recent(now: Instant, since: Option<Instant>, gap: Duration) -> bool {
    since.is_some_and(|t| now.saturating_duration_since(t) < gap)
}

impl Rhythm {
    pub fn bind(&mut self, scope: &Scope) -> bool {
        if self.scope.as_ref() == Some(scope) {
            return false;
        }
        *self = Self {
            scope: Some(scope.clone()),
            ..Self::default()
        };
        true
    }

    pub fn observe(&mut self, now: Instant, scene: String, attention: bool) -> bool {
        let continuous = recent(now, self.sampled, Duration::from_secs(7));
        let changed = scene != self.scene || !continuous;
        if changed {
            if continuous
                && !self.scene.is_empty()
                && !scene.is_empty()
                && !recent(now, self.changed, Duration::from_secs(12))
            {
                self.last_transition = Some(now);
            }
            self.scene = scene;
            self.changed = Some(now);
        }
        self.sampled = Some(now);
        if attention {
            self.focus(now);
        }
        changed || attention
    }

    pub fn focus(&mut self, now: Instant) {
        self.attention = None;
        self.focus_until = Some(now + Duration::from_secs(18));
    }

    pub fn focused(&self, now: Instant) -> bool {
        self.focus_until.is_some_and(|t| now < t)
    }

    pub fn player(&mut self, now: Instant) {
        self.waiting = false;
        self.evidence.clear();
        self.last_player = Some(now);
        self.last_voice = Some(now);
    }

    // Remember multiple contexts so oscillating OCR and A → B → A travel
    // can't repeatedly spend the budget. A player turn starts a new context.
    pub fn reserve(&mut self, keys: &[String], now: Instant) -> bool {
        let recovered = self.opportunity_state(now) == "recovered";
        let mut fresh = false;
        for key in keys {
            for tag in [Some(key.clone()), recovered.then(|| format!("after:{key}"))]
                .into_iter()
                .flatten()
            {
                if self.evidence.contains(&tag) {
                    continue;
                }
                if self.evidence.len() >= 64 {
                    self.evidence.pop_front();
                }
                self.evidence.push_back(tag);
                fresh = true;
            }
        }
        fresh
    }

    pub fn stable_secs(&self, now: Instant) -> u64 {
        self.changed.map_or(0, |at| {
            now.saturating_duration_since(at).as_secs().min(3600)
        })
    }

    pub fn gap(&self, now: Instant) -> Option<u64> {
        self.last_player
            .map(|at| now.saturating_duration_since(at).as_secs().min(3600))
    }

    pub fn opportunity_state(&self, now: Instant) -> &'static str {
        if self
            .focus_until
            .is_some_and(|t| t <= now && recent(now, Some(t), Duration::from_secs(90)))
        {
            "recovered"
        } else if recent(now, self.last_transition, Duration::from_secs(120)) {
            "changed"
        } else {
            "stable"
        }
    }

    pub fn busy(&mut self, now: Instant) {
        self.last_voice = Some(now);
    }

    pub fn spoke(&mut self, now: Instant, text: &str) {
        self.last_spoken = Some(now);
        self.waiting |= text.contains(['？', '?']);
    }

    pub fn playing(&self, now: Instant) -> bool {
        recent(now, self.last_transition, Duration::from_secs(5 * 60))
    }

    pub fn moment(&self, now: Instant) -> ChatMoment {
        if self.playing(now) && self.last_transition > self.last_player {
            ChatMoment::Exploring
        } else if recent(now, self.last_player, Duration::from_secs(5 * 60)) {
            ChatMoment::AfterTalk
        } else {
            ChatMoment::Settled
        }
    }

    pub fn fresh(&self, now: Instant) -> bool {
        !self.scene.is_empty() && recent(now, self.sampled, Duration::from_secs(6))
    }

    /// Send a coarse observation, never the raw scene key, OCR or character.
    pub fn activity(&self, now: Instant) -> &'static str {
        if self.focused(now) {
            match self.attention {
                Some(Attention::Vitals) => "可能正忙，近期有血蓝预警",
                Some(Attention::Target) => "可能正忙，近期选中过怪物",
                Some(Attention::Dialog) => "可能正忙，近期有任务对话",
                None => "可能正忙或有预警",
            }
        } else if !self.fresh(now) {
            "未知"
        } else if recent(now, self.last_transition, Duration::from_secs(30)) {
            "刚换场景"
        } else if recent(now, self.changed, SETTLE) {
            "场景变化中"
        } else {
            "画面稳定"
        }
    }

    pub fn ready_at_pace(
        &self,
        now: Instant,
        last_attempt: Option<Instant>,
        used: usize,
        pace: Pace,
    ) -> Result<(), &'static str> {
        self.ready(now, last_attempt, used, pace.limit)?;
        if recent(now, last_attempt, pace.gap) {
            return Err("按最近的接话情况，多留点时间");
        }
        Ok(())
    }

    pub fn narration(&self, now: Instant) -> bool {
        !self.focused(now)
            && !recent(now, self.last_spoken, Duration::from_secs(35))
            && !recent(now, self.last_voice, Duration::from_secs(18))
    }

    pub fn visual_in_flight(&self, now: Instant) -> bool {
        self.visual
            .as_ref()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) < Duration::from_secs(25))
    }

    pub fn may_compare(&self, now: Instant) -> bool {
        if !self.narration(now)
            || self.waiting
            || self.changed.is_none()
            || recent(now, self.changed, Duration::from_secs(6))
        {
            return false;
        }
        // Let an already dispatched request finish. Repeated camera movement
        // in the same known scene does not unlock another automatic prompt.
        match &self.visual {
            Some((at, key)) if key == &self.scene => {
                self.visual_in_flight(now)
                    || (self.scene.is_empty()
                        && now.saturating_duration_since(*at) >= Duration::from_secs(300))
            }
            _ => true,
        }
    }

    pub fn ready(
        &self,
        now: Instant,
        last_attempt: Option<Instant>,
        used: usize,
        limit: usize,
    ) -> Result<(), &'static str> {
        if !self.fresh(now) {
            return Err("等待可靠的游戏场景");
        }
        if self.focused(now) {
            return Err("正在集中操作，先不打扰");
        }
        if self.waiting {
            return Err("上一句还没接话，先听你说");
        }
        if used >= limit {
            return Err("已达本小时的闲聊上限");
        }
        if recent(now, last_attempt, CHAT_GAP) {
            return Err("刚尝试过闲聊，留点空当");
        }
        if recent(now, self.changed, SETTLE) {
            return Err("刚有变化，等场景稳定");
        }
        if recent(now, self.last_spoken, AFTER_SPEECH) || recent(now, self.last_voice, AFTER_SPEECH)
        {
            return Err("刚聊过，先留点时间");
        }
        if self.visual_in_flight(now) {
            return Err("等这次画面判断结束");
        }
        Ok(())
    }
}
