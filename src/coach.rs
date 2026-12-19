//! Local commentary uses capture timestamps, never the number of UI repaints.
use crate::model::{Evidence, GAME, Kind, Observation, Recognition};
use std::time::{Duration, Instant};

const STABLE: Duration = Duration::from_millis(350);
const FORGET: Duration = Duration::from_secs(6);
const KOBOLD_QUEST: &str = "quest:7";

#[derive(Clone, Debug)]
pub struct Cue {
    pub happened: String,
    pub advice: String,
}

// Keep the three regions independent. A flickering target must not delay a
// quest update, and losing a label is never evidence of a kill or turn-in.
#[derive(Default)]
pub struct Coach {
    last: Option<Instant>,
    place: Track<String>,
    target: Track<String>,
    dead: Track<String>,
    quest: Track<String>,
    count: Track<u8>,
    redridge: Redridge,
}

#[derive(Default)]
struct Track<T> {
    candidate: Option<(T, Instant)>,
    confirmed: Option<(T, Instant)>,
}

struct Change<T> {
    previous: Option<T>,
}

impl<T: PartialEq> Track<T> {
    fn visible(&self, value: &T) -> bool {
        self.confirmed.as_ref().is_some_and(|(old, _)| old == value)
    }

    fn update(&mut self, now: Instant, value: Option<T>) -> Option<Change<T>> {
        if self
            .confirmed
            .as_ref()
            .is_some_and(|(_, seen)| now.duration_since(*seen) >= FORGET)
        {
            self.confirmed = None;
        }
        let Some(value) = value else {
            self.candidate = None;
            return None;
        };
        if self.visible(&value) {
            self.confirmed = Some((value, now));
            self.candidate = None;
            return None;
        }
        match &self.candidate {
            Some((candidate, since)) if *candidate == value => {
                if now.duration_since(*since) < STABLE {
                    return None;
                }
                self.candidate = None;
                let previous = self.confirmed.replace((value, now)).map(|(old, _)| old);
                Some(Change { previous })
            }
            _ => {
                self.candidate = Some((value, now));
                None
            }
        }
    }
}

fn unique<'a>(recognition: &'a Recognition, kinds: &[Kind]) -> Option<&'a Evidence> {
    let mut matching = recognition
        .matches
        .iter()
        .filter(|item| kinds.contains(&item.kind));
    let item = matching.next()?;
    matching.next().is_none().then_some(item)
}

impl Coach {
    pub fn observe(
        &mut self,
        now: Instant,
        observation: &Observation,
        recognition: &Recognition,
    ) -> Option<Cue> {
        if !observation.valid() || self.last.is_some_and(|last| now <= last) {
            return None;
        }
        if self
            .last
            .is_some_and(|last| now.duration_since(last) >= FORGET)
        {
            *self = Self::default();
        }
        self.last = Some(now);
        let place = unique(recognition, &[Kind::Zone, Kind::Instance]);
        let quest = unique(recognition, &[Kind::Quest]);
        let target = unique(recognition, &[Kind::Npc, Kind::Monster]);
        let name = |item: &Evidence| item.name.clone();
        let place_change = self.place.update(now, place.map(name));
        let quest_change = self.quest.update(now, quest.map(name));
        let target_change = self.target.update(now, target.map(name));
        if observation.game != GAME {
            // The current pack owns its hints. IDs can coincide across games.
            return target
                .zip(target_change)
                .or_else(|| quest.zip(quest_change))
                .or_else(|| place.zip(place_change))
                .map(|(item, change)| Cue {
                    happened: label("画面", &item.name, change),
                    advice: item.hint.clone(),
                });
        }
        let marked_dead = target.filter(|item| {
            item.kind == Kind::Monster
                && observation
                    .target
                    .lines()
                    .any(|line| matches!(compact(line).as_str(), "死亡" | "dead"))
        });
        let death_change = self.dead.update(now, marked_dead.map(name));

        let count = quest
            .filter(|item| item.id == KOBOLD_QUEST)
            .and_then(|_| kobold_count(&observation.tracker));
        let (count, count_change) = self.count.progress(now, count);
        if quest_change.is_some() && quest.is_some_and(|item| item.id != KOBOLD_QUEST) {
            self.count = Track::default();
        }

        let mut happened = String::new();
        let mut advice = None;
        if let (Some(item), Some(change)) = (place, place_change) {
            happened.push_str(&label("小地图", &item.name, change));
            advice = Some(match item.id.as_str() {
                "zone:stonewatch" | "zone:three-corners" | "zone:redridge" | "zone:lakeshire" => {
                    item.hint.clone()
                }
                _ if item.kind == Kind::Instance => {
                    "先和队友确认副本难度、你的职责和第一组怪由谁拉。".into()
                }
                _ => "打开地图，先选一个附近的任务标记，再对照追踪栏确认目标。".into(),
            });
        }
        let redridge = self
            .redridge
            .observe(now, &observation.tracker, recognition);
        if let (Some(item), Some(change)) = (quest, quest_change)
            && redridge.is_none()
            && count_change.is_none()
        {
            happened.push_str(&label("任务追踪", &item.name, change));
            advice = Some(item.hint.clone());
        }
        if let (Some(value), Some(change)) = (count, count_change) {
            happened.push_str(&match change.previous {
                Some(old) => format!("「剿灭狗头人」的追踪计数从 {old}/10 变为 {value}/10。"),
                None => format!("任务追踪显示「剿灭狗头人」{value}/10。"),
            });
            advice = Some(kobold_advice(value));
        }
        if let (Some(item), Some(_)) = (marked_dead, death_change) {
            happened.push_str(&format!("目标框显示「{}」死亡。", item.name));
            advice = Some("先确认周围安全，再检查拾取和任务计数。".into());
        } else if let (Some(item), Some(change)) = (target, target_change)
            && marked_dead.is_none()
        {
            happened.push_str(&label("目标框", &item.name, change));
            advice = Some(match item.id.as_str() {
                "monster:kobold-vermin" | "npc:mcbride" => count
                    .map(kobold_advice)
                    .unwrap_or_else(|| item.hint.clone()),
                "monster:blackrock-champion" if self.redridge.champions.visible(&15) => {
                    "刚才看到悬赏计数已满。确认日志显示可交后回湖畔镇找卫兵豪维。".into()
                }
                _ => item.hint.clone(),
            });
        }
        if let Some(cue) = redridge {
            happened.push_str(&cue.happened);
            advice = Some(cue.advice);
        }
        Some(Cue {
            happened,
            advice: advice?,
        })
    }
}

impl Track<u8> {
    // Never reuse a hidden count or announce a transient OCR regression.
    fn progress(&mut self, now: Instant, value: Option<u8>) -> (Option<u8>, Option<Change<u8>>) {
        let value = value.filter(|value| self.confirmed.is_none_or(|(old, _)| *value >= old));
        let change = self.update(now, value);
        (value.filter(|value| self.visible(value)), change)
    }
}

#[derive(Default)]
struct Redridge {
    pair: Track<()>,
    elites: Track<()>,
    champions: Track<u8>,
    claw: Track<u8>,
}

impl Redridge {
    fn observe(&mut self, now: Instant, tracker: &str, result: &Recognition) -> Option<Cue> {
        let has = |id: &str| {
            result
                .matches
                .iter()
                .any(|item| item.kind == Kind::Quest && item.id == id)
        };
        let bounty = has("quest:128");
        let howling = has("quest:126");
        // A quest list can contain both names along with several elite quests.
        // Their co-occurrence never identifies the player's selection.
        let pair_changed = self
            .pair
            .update(now, (bounty && howling).then_some(()))
            .is_some();
        let elites_changed = self
            .elites
            .update(now, (has("quest:115") && has("quest:19")).then_some(()))
            .is_some();
        let text = compact(tracker);
        let (champions, kills_changed) = self.champions.progress(
            now,
            bounty
                .then(|| objective_count(&text, "悬赏黑石氏族", "黑石勇士", 15))
                .flatten(),
        );
        let (claw, claw_changed) = self.claw.progress(
            now,
            howling
                .then(|| objective_count(&text, "群山中的嚎叫", "犹勒的爪子", 1))
                .flatten(),
        );
        if !pair_changed && kills_changed.is_none() && claw_changed.is_none() {
            return elites_changed.then(|| Cue {
                happened: "任务栏同时显示「暗影魔法」和「萨瑞尔祖恩」。".into(),
                advice: "两项都是精英任务，建议组队。收集 3 颗午夜宝珠和萨瑞尔祖恩的头颅，再回湖畔镇找治安官马瑞斯。".into(),
            });
        }
        let both = bounty && howling && self.pair.visible(&());
        let mut happened = String::new();
        if pair_changed || kills_changed.is_some() {
            happened.push_str("画面显示「悬赏：黑石氏族」");
            if let Some(n) = champions {
                happened.push_str(&format!("黑石勇士 {n}/15"));
            }
            happened.push('。');
        }
        if pair_changed || claw_changed.is_some() {
            happened.push_str("任务栏显示「群山中的嚎叫」");
            if let Some(n) = claw {
                happened.push_str(&format!("犹勒的爪子 {n}/1"));
            }
            happened.push('。');
        }
        let mut advice = String::new();
        if pair_changed || claw_changed.is_some() {
            match claw {
                Some(1) => {}
                Some(_) => advice.push_str("先清犹勒身边的豺狼人，打完犹勒记得拾取爪子。"),
                None => advice.push_str("先核对犹勒的爪子，缺的话清掉周围的豺狼人再打犹勒。"),
            }
        }
        if pair_changed || kills_changed.is_some() {
            match champions {
                Some(15) => {}
                Some(n) if kills_changed.is_some_and(|change| change.previous.is_some()) => {
                    advice.push_str(&format!("还差 {} 名黑石勇士。", 15 - n));
                }
                Some(n) => advice.push_str(&format!(
                    "还差 {} 名黑石勇士，到北面通往燃烧平原的路西找。",
                    15 - n
                )),
                None => advice.push_str("核对悬赏进度，缺的黑石勇士去北面通往燃烧平原的路西找。"),
            }
        }
        if advice.is_empty() && both && (champions != Some(15) || claw != Some(1)) {
            // A completed objective does not make the other quest ready.
            advice.push_str(if claw == Some(1) {
                "爪子已收集齐。"
            } else {
                "悬赏计数已满。"
            });
        }
        if advice.is_empty() {
            advice.push_str("确认任务日志显示可交后回湖畔镇。");
            if claw == Some(1) {
                advice.push_str("把爪子交给弗纳·奥斯古。");
            }
            if champions == Some(15) {
                advice.push_str("找卫兵豪维复命。");
            }
        }
        if elites_changed {
            advice.push_str("「暗影魔法」和「萨瑞尔祖恩」是精英任务，建议留到组队。");
        }
        Some(Cue { happened, advice })
    }
}

// Require title, exact objective and matching fraction to be adjacent, in
// either UI order. A number elsewhere in the log cannot satisfy this test.
fn objective_count(text: &str, title: &str, objective: &str, total: u8) -> Option<u8> {
    // The tracker and open journal may show the same objective twice.
    let mut count = None;
    for details in text.split(title).skip(1).filter(|s| s.contains(objective)) {
        let value = adjacent_count(details, objective, total)?;
        if count.replace(value).is_some_and(|old| old != value) {
            return None;
        }
    }
    count
}

fn adjacent_count(details: &str, objective: &str, total: u8) -> Option<u8> {
    let (before, after) = details.split_once(objective)?;
    if after.contains(objective) {
        return None;
    }
    let before = if objective == "黑石勇士" {
        ["已消灭", "已击杀", "消灭", "击杀", "杀死"]
            .iter()
            .find_map(|verb| before.strip_suffix(verb))
            .unwrap_or(before)
    } else {
        before
    };
    let fraction_char = |c: char| c.is_ascii_digit() || c == '/';
    let fraction = if before.is_empty() {
        &after[..after.find(|c| !fraction_char(c)).unwrap_or(after.len())]
    } else if !after.starts_with(fraction_char) {
        before
    } else {
        return None;
    };
    let (digits, denominator) = fraction.split_once('/')?;
    let value = digits.parse::<u8>().ok()?;
    (value <= total && digits == value.to_string() && denominator == total.to_string())
        .then_some(value)
}

fn kobold_advice(value: u8) -> String {
    if value == 10 {
        "「剿灭狗头人」计数已满。先确认任务日志标为可交，再找治安官玛克布莱德复命。".into()
    } else {
        format!("还差 {} 只狗头人歹徒。", 10 - value)
    }
}

fn label(region: &str, current: &str, change: Change<String>) -> String {
    match change.previous {
        Some(old) => format!("{region}从「{old}」变为「{current}」。"),
        None => format!("{region}显示「{current}」。"),
    }
}

// WinRT may insert spaces between Chinese characters and flatten line breaks.
// Reject unrelated intervening text, multiple fractions and uncertain totals.
fn compact(tracker: &str) -> String {
    tracker
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '：'))
        .map(|c| match c {
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            '／' => '/',
            _ => c.to_ascii_lowercase(),
        })
        .collect()
}

fn kobold_count(tracker: &str) -> Option<u8> {
    let text = compact(tracker);
    let (left, right) = text.split_once('/')?;
    let suffix = right.strip_prefix("10")?;
    if suffix.starts_with(|c: char| c.is_ascii_digit()) || suffix.contains('/') {
        return None;
    }
    let (_, objective) = left
        .rsplit_once("剿灭狗头人")
        .or_else(|| left.rsplit_once("koboldcampcleanup"))?;
    let prefix = objective.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = &objective[prefix.len()..];
    let prefix = prefix.trim_matches([':', '：', '(', '（', '[', ']', '·']);
    if !matches!(
        prefix,
        "" | "狗头人歹徒"
            | "已杀死狗头人歹徒"
            | "已消灭狗头人歹徒"
            | "koboldvermin"
            | "koboldverminslain"
    ) {
        return None;
    }
    let count = digits.parse::<u8>().ok()?;
    (count <= 10 && digits.len() <= 2).then_some(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GAME, recognize};

    fn sample(map: &str, quest: &str, target: &str) -> Observation {
        Observation {
            game: GAME.into(),
            minimap: map.into(),
            tracker: quest.into(),
            target: target.into(),
        }
    }

    fn replay() -> impl FnMut(u64, &Observation) -> Option<Cue> {
        let mut coach = Coach::default();
        let start = Instant::now();
        move |millis, frame| {
            coach.observe(
                start + Duration::from_millis(millis),
                frame,
                &recognize(frame),
            )
        }
    }

    #[test]
    fn independent_regions_merge_and_resist_flicker() {
        let mut see = replay();
        let first = sample("北郡山谷", "剿灭狗头人 3/10", "狗头人歹徒");
        assert!(see(0, &first).is_none());
        assert!(see(100, &first).is_none());
        let cue = see(500, &first).unwrap();
        for label in ["北郡山谷", "剿灭狗头人", "3/10", "狗头人歹徒"] {
            assert!(cue.happened.contains(label));
        }
        assert!(cue.advice.contains("还差 7"));
        assert!(see(1000, &first).is_none());
        let other = sample("闪金镇", "剿灭狗头人 4/10", "玛克布莱德");
        assert!(see(1500, &other).is_none());
        let next = sample("北郡山谷", "剿灭狗头人 4/10", "");
        let cue = see(2000, &next).unwrap();
        assert!(cue.happened.contains("从 3/10 变为 4/10"));
        assert_eq!(cue.advice, "还差 6 只狗头人歹徒。");
        assert!(!cue.happened.contains("玛克布莱德"));
        assert!(see(2500, &other).is_none());
        let cue = see(3000, &other).unwrap();
        assert!(
            cue.happened
                .contains("从「狗头人歹徒」变为「治安官玛克布莱德」")
        );
        assert!(cue.happened.contains("从「北郡山谷」变为「闪金镇」"));
        assert!(see(3500, &other).is_none());
    }

    #[test]
    fn full_counter_is_not_a_turn_in_and_old_frames_do_not_reverse_it() {
        let mut see = replay();
        let full = sample("", "剿灭狗头人 10/10", "");
        let low = sample("", "剿灭狗头人 1/10", "");
        assert!(see(0, &full).is_none());
        let cue = see(500, &full).unwrap();
        assert!(cue.advice.contains("确认任务日志"));
        assert!(!cue.happened.contains("已交"));
        assert!(see(200, &low).is_none());
        assert!(see(1000, &low).is_none());
        assert!(see(1500, &low).is_none());
        let target = sample("", "剿灭狗头人 10/10", "狗头人歹徒");
        assert!(see(2000, &target).is_none());
        assert!(see(2500, &target).unwrap().advice.contains("复命"));
        assert!(see(9000, &low).is_none());
        let cue = see(9500, &low).unwrap();
        assert!(!cue.happened.contains("10/10"));
        assert!(cue.advice.contains("还差 9"));
    }

    #[test]
    fn ambiguity_breaks_stability_and_missing_text_is_silent() {
        let mut see = replay();
        let one = sample("西部荒野", "迪菲亚兄弟会", "重拳先生");
        let many = sample(
            "西部荒野 闪金镇",
            "迪菲亚兄弟会 剿灭狗头人 1/10",
            "重拳先生 范克里夫",
        );
        let empty = sample("", "", "");
        assert!(see(0, &one).is_none());
        assert!(see(500, &many).is_none());
        assert!(see(1000, &many).is_none());
        assert!(see(1500, &one).is_none());
        let cue = see(2000, &one).unwrap();
        assert!(cue.advice.contains("坦克"));
        assert!(see(2500, &empty).is_none());
        assert!(see(3000, &empty).is_none());
        assert!(see(3500, &one).is_none());
        assert!(see(4000, &one).is_none());
        let quest = sample("", "剿灭狗头人", "");
        assert!(see(4500, &quest).is_none());
        let cue = see(5000, &quest).unwrap();
        assert!(
            cue.happened
                .contains("从「迪菲亚兄弟会」变为「剿灭狗头人」")
        );
        assert!(!cue.advice.contains("还差"));
    }

    #[test]
    fn death_needs_a_separate_stable_status_and_a_known_target() {
        let mut see = replay();
        let live = sample("", "", "黑石哨兵");
        let dead = sample("", "", "黑石哨兵\n死 亡");
        let missing = sample("", "", "死亡");
        assert!(see(0, &live).is_none());
        assert!(see(500, &live).unwrap().happened.contains("黑石哨兵"));
        assert!(see(1000, &dead).is_none());
        assert!(see(1500, &missing).is_none());
        assert!(see(2000, &dead).is_none());
        let cue = see(2500, &dead).unwrap();
        assert!(cue.happened.contains("死亡"));
        assert!(!cue.happened.contains("击杀"));
        assert!(see(3000, &dead).is_none());
    }

    #[test]
    fn count_requires_an_unambiguous_supported_objective() {
        assert_eq!(
            kobold_count("剿 灭 狗头 人 狗头人歹徒： ７ ／ １０"),
            Some(7)
        );
        assert_eq!(
            kobold_count("Kobold Camp Cleanup 2 / 10 Kobold Vermin slain"),
            Some(2)
        );
        for tracker in [
            "迪菲亚兄弟会 5/10",
            "剿灭狗头人 5/10 其他任务 6/8",
            "剿灭狗头人 其他任务 5/10",
            "剿灭狗头人 5/100",
            "剿灭狗头人 11/10",
            "剿灭狗头人 -1/10",
            "剿灭狗头人 2/8",
            "剿灭狗头人 O/10",
            "剿灭狗头人 已完成",
        ] {
            assert_eq!(kobold_count(tracker), None, "{tracker}");
        }
    }

    #[test]
    fn an_increment_does_not_repeat_the_route_or_the_other_quest() {
        let mut see = replay();
        let log = |n| {
            sample(
                "",
                &format!("悬赏：黑石氏族 {n}/15 黑石勇士\n群山中的嚎叫 0/1 犹勒的爪子"),
                "",
            )
        };
        assert!(see(0, &log(1)).is_none());
        assert!(see(500, &log(1)).unwrap().advice.contains("拾取爪子"));
        assert!(see(1000, &log(2)).is_none());
        let next = see(1500, &log(2)).unwrap();
        assert_eq!(next.advice, "还差 13 名黑石勇士。");
        assert!(!next.happened.contains("爪子"));
    }

    #[test]
    fn a_completed_bounty_takes_priority_over_hunting_the_target() {
        let mut see = replay();
        let found = sample("石堡高塔", "悬赏：黑石氏族\n15/15 黑石勇士", "黑石勇士");
        assert!(see(0, &found).is_none());
        let cue = see(700, &found).unwrap();
        assert!(cue.happened.contains("15/15"));
        assert!(cue.advice.contains("卫兵豪维"));
        assert!(!cue.advice.contains("拉落单"));
        assert!(see(1400, &found).is_none());
    }

    #[test]
    fn redridge_log_keeps_objectives_separate_and_never_claims_selection() {
        let mut see = replay();
        let log = |kills, claw| {
            sample(
                "赤脊山",
                &format!(
                    "暗影魔法 1/3 午夜宝珠\n悬赏：黑石氏族\n{kills}/15 消灭黑石勇士\n群山中的嚎叫\n{claw}/1 犹勒的爪子\n萨瑞尔祖恩 0/1 萨瑞尔祖恩的头颅"
                ),
                "黑石勇士",
            )
        };
        assert!(see(0, &log(1, 0)).is_none());
        let cue = see(500, &log(1, 0)).unwrap();
        assert!(cue.happened.contains("黑石勇士 1/15"));
        assert!(cue.happened.contains("犹勒的爪子 0/1"));
        assert!(!cue.happened.contains("选中"));
        assert!(cue.advice.contains("还差 14 名黑石勇士"));
        assert!(cue.advice.contains("拾取爪子"));
        assert!(cue.advice.contains("精英任务"));
        assert!(see(1000, &log(15, 1)).is_none());
        assert!(see(1500, &log(1, 0)).is_none());
        assert!(see(2000, &log(2, 1)).is_none());
        let cue = see(2500, &log(2, 1)).unwrap();
        assert!(cue.advice.contains("还差 13"));
        assert!(!cue.advice.contains("再打犹勒"));
        assert!(see(3000, &log(15, 1)).is_none());
        let done = see(3500, &log(15, 1)).unwrap();
        assert!(done.advice.contains("卫兵豪维"));
        assert!(done.advice.contains("弗纳·奥斯古"));
        assert!(see(4000, &log(15, 1)).is_none());
    }

    #[test]
    fn no_progress_from_unrelated_or_malformed_redridge_counts() {
        let same = "悬赏黑石氏族1/15消灭黑石勇士悬赏黑石氏族1/15黑石勇士";
        assert_eq!(
            objective_count(same, "悬赏黑石氏族", "黑石勇士", 15),
            Some(1)
        );
        for text in [
            "悬赏黑石氏族1/15消灭黑石勇士悬赏黑石氏族2/15黑石勇士",
            "悬赏黑石氏族 1/15 其他任务 黑石勇士",
            "悬赏黑石氏族 16/15 消灭黑石勇士",
            "悬赏黑石氏族 1/1 消灭黑石勇士",
            "悬赏黑石氏族 1/15 消灭黑石勇士 2/15",
            "悬赏黑石氏族 1/15 消灭黑石勇士 黑石勇士 2/15",
            "悬赏黑石氏族 1/15 群山中的嚎叫 犹勒的爪子 0/1",
        ] {
            assert_eq!(
                objective_count(&compact(text), "悬赏黑石氏族", "黑石勇士", 15),
                None,
                "{text}"
            );
        }
        let mut see = replay();
        let titles = sample(
            "湖畔镇",
            "群山中的嚎叫 0/1 萨瑞尔祖恩的头颅 悬赏：黑石氏族 1/15",
            "",
        );
        assert!(see(0, &titles).is_none());
        let cue = see(500, &titles).unwrap();
        assert!(!cue.happened.contains('/'));
        assert!(!cue.advice.contains("还差"));
        assert!(cue.advice.contains("犹勒") && cue.advice.contains("黑石勇士"));
        let reversed = sample(
            "湖畔镇",
            "群山中的嚎叫 犹勒的爪子：１／１ 悬赏:黑石氏族 消灭黑石勇士：３／１５",
            "",
        );
        assert!(see(1000, &reversed).is_none());
        let cue = see(1500, &reversed).unwrap();
        assert!(cue.happened.contains("爪子 1/1"));
        assert!(cue.advice.contains("还差 12"));
    }

    #[test]
    fn canonical_journal_rows_and_elite_only_list() {
        let mut see = replay();
        let elites = sample("", "暗影魔法\n萨瑞尔祖恩", "");
        assert!(see(0, &elites).is_none());
        let cue = see(500, &elites).unwrap();
        assert!(cue.advice.contains("组队"));
        assert!(!cue.happened.contains("选中"));
        let journal = sample(
            "",
            "悬赏：黑石氏族\n1/15 黑石勇士\n群山中的嚎叫\n0/1 犹勒的爪子\n暗影魔法\n萨瑞尔祖恩",
            "",
        );
        assert!(see(1000, &journal).is_none());
        let cue = see(1500, &journal).unwrap();
        assert!(cue.happened.contains("1/15") && cue.happened.contains("0/1"));
        assert!(cue.advice.contains("14 名黑石勇士"));
        assert!(see(2000, &journal).is_none());
    }
}
