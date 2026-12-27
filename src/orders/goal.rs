//! Extract hints for the pilot. The original instruction remains authoritative,
//! including counts, names, constraints and any speech recognition mistakes.
use super::{CHARACTER, Order, non_command, normalized, parse, request, strip};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Hunt,
    TurnIn,
    Flight { destination: Option<String> },
    Corpse,
    Navigate,
    Other,
}

/// A search and a trip share the flight skill, but only a trip can open
/// the route map. Keep these permissions local to the requesting clause.
pub(crate) struct ScopedStage {
    pub stage: Stage,
    pub clause: String,
    pub seek_only: bool,
    pub master_role: Option<&'static str>,
    pub forward_route: bool,
}

impl ScopedStage {
    pub(crate) fn new(stage: Stage, clause: &str) -> Self {
        Self {
            stage,
            clause: clause.into(),
            seek_only: false,
            master_role: None,
            forward_route: false,
        }
    }
}

fn starts(text: &str, prefixes: &str) -> bool {
    prefixes.split_whitespace().any(|p| text.starts_with(p))
}

fn contains(text: &str, words: &str) -> bool {
    words.split_whitespace().any(|word| text.contains(word))
}

const NEARBY: &str = "在附近 附近 周围 周边 这附近 就近 前面 身边 这里";

// Aliases apply only to spoken titles, never to a character name or OCR.
const MASTER_NAMES: &[(&str, &str)] = &[
    ("狮鹫管理员", "狮鹫管理员"),
    ("施交管理员", "狮鹫管理员"),
    ("施救管理员", "狮鹫管理员"),
    ("双足飞龙管理员", "双足飞龙管理员"),
    ("角鹰兽管理员", "角鹰兽管理员"),
    ("龙鹰管理员", "龙鹰管理员"),
    ("蝙蝠管理员", "蝙蝠管理员"),
    ("飞行管理员", "飞行管理员"),
    ("飞行师", "飞行管理员"),
];

/// Resolve a complete spoken title for a read-only query. This is deliberately
/// not an order parser and cannot establish permission to act.
pub fn master_title(word: &str) -> Option<&'static str> {
    MASTER_NAMES
        .iter()
        .find_map(|&(name, role)| (name == word).then_some(role))
}

// Keep the entire noun phrase. A failed click parse must not fall through
// to an open-ended goal just because the player started with “请帮我”.
pub(super) fn click_object(text: &str) -> Option<&str> {
    let body = strip(text, "用鼠标 鼠标");
    let keyed = strip(body, "用右键 用左键 右键 左键");
    let target = strip(keyed, "右击 左击 单击 点击 点 互动 交互");
    if body != target {
        return Some(strip(target, "一下"));
    }
    let with = strip(text, "跟 和 与");
    if with == text {
        return None;
    }
    let target = ["互动一下", "互动", "交互", "对话"]
        .iter()
        .find_map(|s| with.strip_suffix(s))?;
    (target != "目标").then_some(target)
}

fn npc_name(name: &str) -> bool {
    (2..=24).contains(&name.chars().count())
        && name.chars().any(char::is_alphabetic)
        && name.chars().all(|c| c.is_alphabetic() || "·•-".contains(c))
        && !starts(
            name,
            "会 能 可以 没有 为啥 有啥 要去 去找 有用 没用 以后 之前 就 这里 那里 后没",
        )
        && !contains(
            name,
            "的 了 吗 谁 哪 是不是 不能 不要 先别 别点 再 然后 接着 之后 坐飞机 飞到 飞去 飞往 交任务 \
             打开 点击 右键 互动 左键 旁边 玩家 名字 位置 协会 按钮 链接 下载 界面 屏幕 头像 菜单 \
             购买 点赞 个赞 对话框 没反应 没有反应",
        )
        && !MASTER_NAMES.iter().any(|(title, _)| name.contains(title))
}

pub(super) fn click_order<'a>(text: &str, target: &'a str) -> Option<(Order, Option<&'a str>)> {
    if matches!(
        text,
        "点" | "点击"
            | "点一下"
            | "点一次"
            | "点他"
            | "点它"
            | "点他一下"
            | "点它一下"
            | "点击他"
            | "点击它"
            | "点击一下"
            | "右键点"
            | "右键点击"
            | "右键点一下"
            | "右键点击一下"
            | "右击"
    ) {
        return Some((Order::ClickAgain, None));
    }
    // A second action, including travel, needs the complete original goal.
    for sep in ["然后", "接着", "之后", "再", "，", ","] {
        if let Some((first, tail)) = target.split_once(sep) {
            let action = strip(tail, "然后 接着 再");
            if !non_command(action)
                && super::is_goal(action, false)
                && click_npc(text, first.trim_end_matches(['，', ','])).is_some()
            {
                return Some((Order::Goal, None));
            }
        }
    }
    click_npc(text, target)
}

fn click_npc<'a>(text: &str, target: &'a str) -> Option<(Order, Option<&'a str>)> {
    let verb = strip(text, "用鼠标 鼠标");
    let left = starts(verb, "用左键 左键 左击");
    let right = starts(verb, "用右键 右键 右击 互动 交互 跟 和 与");
    if (left && contains(text, "右键 右击 互动 交互 对话"))
        || (right && contains(text, "左键 左击"))
    {
        return None;
    }
    let target = target.strip_suffix("一下").unwrap_or(target);
    let target = strip(target, "前面的 眼前的 附近的 画面里的 屏幕上的");
    let target = strip(target, "这个 那个 这位 那位 前面那个 眼前这个");
    for &(word, role) in MASTER_NAMES {
        let Some(name) = target
            .trim_end_matches(['>', '》', '〉'])
            .strip_suffix(word)
            .or_else(|| {
                target
                    .trim_start_matches(['<', '《', '〈'])
                    .strip_prefix(word)
            })
        else {
            continue;
        };
        let name = name.trim_matches([
            '，', ',', '·', '「', '」', '“', '”', '<', '>', '《', '》', '〈', '〉',
        ]);
        if name.is_empty() || npc_name(name) {
            // Clicking a flight master opens the dialogue unless the player
            // expressly requested left-button selection only.
            if left {
                return Some((
                    Order::ClickTarget { right: false },
                    Some(if name.is_empty() { role } else { name }),
                ));
            }
            return Some((Order::ClickMaster(role), (!name.is_empty()).then_some(name)));
        }
        return None;
    }
    // A short “点…” is also common in conversation. Require an NPC marker,
    // a known role, or a name after an explicit mouse instruction.
    let name = strip(target, "npc");
    let name = name.strip_suffix("npc").unwrap_or(name);
    if matches!(
        target,
        "npc" | "旅店老板" | "任务交付人" | "商人" | "铁匠" | "银行职员"
    ) || (npc_name(name)
        && (name != target
            || name.contains('·')
            || ((left || right || starts(verb, "点击 单击 点一下")) && name.chars().count() >= 3)))
    {
        return Some((
            Order::ClickTarget { right },
            (!name.is_empty()).then_some(name),
        ));
    }
    None
}

fn master_request(text: &str) -> Option<(&'static str, &str)> {
    let rest = strip(text, super::TURN_AROUND);
    let text = if rest == text {
        text
    } else {
        strip(rest, "然后 接着 再")
    };
    let travel = strip(
        text,
        "带我去 带我到 带我 回去 去 走到 跑到 走向 跑向 前往 导航到 靠近",
    );
    let body = strip(travel, "在附近 附近的 附近");
    let target = strip(body, "只找 寻找 找一下 找一找 找找 找到 找");
    if travel == text && target == body {
        return None;
    }
    let target = strip(target, "附近的 附近 最近的 那个 前面的 旁边的 这位 那位");
    MASTER_NAMES.iter().find_map(|&(word, role)| {
        let tail = target.strip_prefix(word)?;
        // Keep the separator so the initial command check can still
        // recognize a second clause, e.g. “带我去管理员那里，先别点”.
        let tail = "那里 那儿 那边 那 身边 旁边 面前 跟前"
            .split_whitespace()
            .find_map(|suffix| tail.strip_prefix(suffix))
            .unwrap_or(tail);
        Some((role, tail))
    })
}

fn search_role(text: &str) -> Option<&'static str> {
    let (role, tail) = master_request(text)?;
    (tail.trim_end_matches(['吧', '呀', '啊', '啦']).is_empty()
        || starts(tail, "就停 找到就停 停下 先别 不要 别 不坐 不飞 不用 不点")
        || tail.starts_with(['，', ',', '。', '；', ';', '！', '!', '、'])
        || starts(tail, "再 然后 接着 之后 随后 最后"))
    .then_some(role)
}

pub(super) fn non_directive(text: &str) -> bool {
    let action = strip(strip(text, "去 回去"), NEARBY);
    master_title(text).is_some()
        || (master_request(text).is_some()
            && flight_tail(text).is_none()
            && search_role(text).is_none())
        || starts(
            action,
            "别 不要 不用 先别 先不 杀怪太慢 杀怪很慢 打怪太慢 打怪很慢",
        )
        || (contains(text, "坐飞机 乘飞机 搭飞机 飞到 飞往 飞去")
            && (contains(
                text,
                "明天 昨天 后天 上次 机票 航班 登机 机场 行李 出差 旅游 身份证 护照 机舱 几分钟 多长时间 的时候 坐飞机很 坐飞机好 坐飞机太 坐飞机真 坐飞机要 坐飞机的",
            ) || text.ends_with("坐飞机了")))
}

// Return the actual words following the flight request, including an empty
// tail if the player asked to fly without naming a destination.
fn flight_tail(body: &str) -> Option<&str> {
    let body = master_request(body).map_or_else(|| strip(body, "去"), |(_, tail)| tail);
    let trip = strip(
        body,
        "坐飞机 坐个飞机 坐一下飞机 乘飞机 搭飞机 乘坐飞机 搭乘飞机",
    );
    if trip != body {
        let dest = strip(trip, "飞到 飞往 飞去 前往 去往 去 到");
        return (dest != trip || trip.is_empty() || starts(trip, "再 接着 然后 随后 最后"))
            .then_some(dest);
    }
    let dest = strip(body, "飞到 飞往 飞去");
    (dest != body).then_some(dest)
}

fn objective(body: &str) -> Option<Stage> {
    let action = strip(body, "去 回去 回城 回来");
    if starts(
        action,
        "跑尸 找尸体 找我的尸体 找回尸体 找一下尸体 寻找尸体 找到尸体 回到尸体 跑到尸体",
    ) || matches!(action, "复活" | "复活自己")
    {
        return Some(Stage::Corpse);
    }
    // Accept the duplicated/homophone syllables in “去叫交任务” only in
    // the hand-in phrase. Never rewrite the player's words or 接任务.
    if starts(
        action,
        "交任务 交付任务 提交任务 交一下任务 交交任务 叫交任务 缴任务 交掉任务 把任务交",
    ) || (starts(action, "返回 找 回到") && action.ends_with("交任务"))
        || (action.starts_with('把') && contains(action, "任务交 任务提交"))
    {
        return Some(Stage::TurnIn);
    }
    if starts(
        action,
        "沿着 沿路 顺着 朝着 走到 跑到 前往 走向 跑向 绕到 导航到 带我去 带我到 移动到 移动至 靠近 走近 前进到",
    ) {
        return Some(Stage::Navigate);
    }
    let target = strip(action, NEARBY);
    if starts(
        target,
        "杀怪 打怪 刷怪 清怪 找怪打 击杀 击败 杀死 杀掉 打死 打掉 消灭",
    ) || (starts(target, "杀 打 清 刷")
        && !starts(target, "打开 打听 打字")
        && contains(target, "怪 敌人 野兽 只"))
        || (target.starts_with("把")
            && contains(target, "怪 敌人")
            && contains(target, "杀掉 击杀 消灭 清掉 打死"))
    {
        return Some(Stage::Hunt);
    }
    None
}

pub(super) fn starts_goal(body: &str) -> bool {
    flight_tail(body).is_some() || search_role(body).is_some() || objective(body).is_some()
}

// Use only when a flight destination is pending. A bare place name is
// never enough to start a new game command.
pub fn destination_reply(text: &str) -> Option<String> {
    let text = text
        .trim()
        .trim_end_matches(['。', '.', '！', '!', '吧'])
        .trim();
    let place = flight_tail(text).unwrap_or_else(|| strip(text, "那就去 就去 前往 去往 去 到"));
    let place = place
        .trim()
        .trim_matches(['“', '”', '「', '」', '"'])
        .trim();
    let key = normalized(place);
    if !(2..=24).contains(&key.chars().count())
        || !place
            .chars()
            .all(|c| c.is_alphanumeric() || " ·-'".contains(c))
        || !place.chars().any(char::is_alphabetic)
        || non_command(&key)
        || super::classify(&key).is_some()
        || MASTER_NAMES.iter().any(|(name, _)| key.contains(name))
        || starts(
            &key,
            "随便 任意 随意 取消 停 暂停 算了 算啦 再说 先别 先不 你 我 帮我 找 去 到 飞到 飞去 飞往 坐飞机 等会 等下 晚点 先等",
        )
        || contains(
            &key,
            "哪 目的地 最近 附近 任务 那里 这里 那边 这边 那儿 这儿 随便 都行 等等 之后 然后 再去 地方 或者 飞行点 在你 在我 后面 前面 左边 右边 身后",
        )
        || matches!(
            key.as_str(),
            "好的"
                | "可以"
                | "主城"
                | "城里"
                | "城镇"
                | "继续"
                | "谢谢"
                | "回去"
                | "回城"
                | "返回"
                | "没有"
                | "都可以"
                | "ok"
        )
    {
        return None;
    }
    Some(place.to_owned())
}

// Prefix matching ignores spaces and ASCII case. Recover the exact spelling
// from this clause before handing a proposed destination to the pilot.
fn original_tail<'a>(clause: &'a str, tail: &str) -> Option<&'a str> {
    let length = tail.chars().count().checked_sub(1)?;
    let (start, _) = clause
        .char_indices()
        .rev()
        .filter(|(_, c)| !c.is_whitespace())
        .nth(length)?;
    Some(&clause[start..])
}

/// Return an ordered set of goals for a confirmed game instruction. Unknown
/// instructions stay with the general pilot. Speech and questions never
/// become executable just because a later clause mentions a game action.
pub fn plan(text: &str) -> Vec<Stage> {
    scoped_plan(text)
        .into_iter()
        .map(|step| step.stage)
        .collect()
}

// Keep quantities and explicit names scoped to the clause that authorized them.
pub(crate) fn scoped_plan(text: &str) -> Vec<ScopedStage> {
    if parse(text) != Some(Order::Goal) {
        return Vec::new();
    }
    let mut stages: Vec<ScopedStage> = Vec::new();
    for mut clause in text.split(['，', ',', '。', '；', ';', '！', '!', '、']) {
        while !clause.is_empty() {
            clause = strip(
                clause.trim(),
                "然后 接着 之后 最后 随后 完成后 结束后 打完后 杀完后 到达后 交完后 再 先",
            );
            if non_command(&normalized(clause)) {
                break;
            }
            let next = ["然后", "接着", "之后", "随后", "最后", "再"]
                .iter()
                .filter_map(|sep| clause.find(sep).map(|index| (index, sep.len())))
                .min();
            let (part, rest) = next.map_or((clause, ""), |(i, n)| (&clause[..i], &clause[i + n..]));
            clause = rest;
            let part = part.trim().trim_end_matches(['吧', '啊', '啦', '呀']);
            let line = normalized(part);
            let req = request(&line);
            let action = strip(strip(req.body, CHARACTER), "执行 一直 持续 先");
            if action.is_empty() || non_command(action) || super::control_only(&req) {
                continue;
            }
            // The turn describes where to look. A separate generic stage
            // cannot verify an exact heading from one screenshot and would
            // prevent the subsequent local title check from ever running.
            if master_request(action).is_some()
                && stages.last().is_some_and(|s| {
                    s.stage == Stage::Other
                        && parse(&s.clause) == Some(Order::Move(super::Direction::TurnAround))
                })
            {
                stages.pop();
            }
            if let Some(ScopedStage {
                stage:
                    Stage::Flight {
                        destination: slot @ None,
                    },
                seek_only: false,
                ..
            }) = stages.last_mut()
                && starts(action, "去 到 前往 飞到 飞去 飞往")
                && let Some(destination) = destination_reply(part)
            {
                *slot = Some(destination);
            } else if let Some(tail) = flight_tail(action) {
                let place = original_tail(part, tail).unwrap_or_default();
                let turn_in = ["去交任务", "交任务"]
                    .iter()
                    .find_map(|end| place.strip_suffix(end));
                let destination = destination_reply(turn_in.unwrap_or(place));
                let mut step = ScopedStage::new(Stage::Flight { destination }, part);
                step.master_role = master_request(action).map(|(role, _)| role);
                // Only an explicit flight verb in the next clause can combine
                // a search with boarding. "找狮鹫管理员，再去桥头" is not a fare.
                if step.master_role.is_none() && stages.last().is_some_and(|s| s.seek_only) {
                    let search = stages.pop().expect("matched preceding search");
                    step.master_role = search.master_role;
                    step.clause = format!("{}，{part}", search.clause);
                }
                stages.push(step);
                if turn_in.is_some() {
                    stages.push(ScopedStage::new(Stage::TurnIn, part));
                }
            } else if let Some(role) = search_role(action) {
                let mut step = ScopedStage::new(Stage::Flight { destination: None }, part);
                step.master_role = Some(role);
                step.seek_only = true;
                stages.push(step);
            } else if let Some(stage) = objective(action) {
                stages.push(ScopedStage::new(stage, part));
            } else if !matches!(stages.last().map(|s| &s.stage), Some(Stage::Other))
                && (stages.is_empty()
                    || super::is_goal(action, req.conversational)
                    || super::movement(action).is_some())
            {
                // General steps share one pilot pass over the full instruction.
                // Keep a direction sequence such as “往前走到路口再左转”
                // together. A zone reading can't verify its final turn.
                let mut step = ScopedStage::new(Stage::Other, part);
                let forward = strip(action, "往前 向前 朝前");
                let landmark = strip(forward, "走到 跑到 移动到");
                step.forward_route =
                    forward != action && landmark != forward && !landmark.is_empty();
                stages.push(step);
            }
        }
    }
    if stages.is_empty() {
        stages.push(ScopedStage::new(Stage::Other, text));
    }
    stages
}

#[cfg(test)]
mod tests {
    use super::Stage::*;
    use super::*;

    fn flight(place: &str) -> Stage {
        Flight {
            destination: Some(place.into()),
        }
    }

    #[test]
    fn game_terms_route_to_the_pilot_without_changing_the_original_order() {
        for (line, expected) in [
            ("去附近杀怪", Hunt),
            ("帮我打周围的怪", Hunt),
            ("附近清几只怪", Hunt),
            ("把附近那只怪打死", Hunt),
            ("去叫交任务", TurnIn),
            ("去交交任务", TurnIn),
            ("去缴任务", TurnIn),
            ("去交任务", TurnIn),
            ("帮我把已完成的任务交了", TurnIn),
            ("去坐飞机", Flight { destination: None }),
            ("去坐飞机，别花钱", Flight { destination: None }),
            ("去找飞行管理员坐飞机去暴风城", flight("暴风城")),
            ("坐飞机去暴风城", flight("暴风城")),
            ("飞到湖畔镇", flight("湖畔镇")),
            ("去坐飞机，飞到湖畔镇。", flight("湖畔镇")),
            ("赶紧飞到 Booty Bay！", flight("Booty Bay")),
            ("OK已经可以了，快去找尸体。", Corpse),
            ("帮我去找尸体，先别点复活", Corpse),
            ("移动到目标附近", Navigate),
            ("控制人物移动至桥头", Navigate),
            ("靠近目标", Navigate),
            ("前进到路口", Navigate),
            ("你可以替我移动，快去找尸体。", Corpse),
            ("去接任务", Other),
            ("去交接任务", Other),
            ("去找旅店老板", Other),
            ("打开地图", Other),
            ("帮我守住大门", Other),
        ] {
            assert_eq!(parse(line), Some(Order::Goal), "{line}");
            assert_eq!(plan(line), [expected], "{line}");
        }
    }

    #[test]
    fn stages_follow_the_order_of_the_spoken_actions() {
        assert_eq!(plan("往前走到路口再左转"), [Other]);
        assert_eq!(
            plan("往前走到路口再左转，去附近杀怪，再向后退，最后打开地图"),
            [Other, Hunt, Other]
        );
        assert_eq!(
            plan("去附近杀怪，然后去交任务，最后去坐飞机"),
            [Hunt, TurnIn, Flight { destination: None }]
        );
        assert_eq!(plan("附近清几只怪再回去交任务"), [Hunt, TurnIn]);
        assert_eq!(
            plan("先去附近杀怪，杀完后去叫交任务，然后去坐飞机。"),
            [Hunt, TurnIn, Flight { destination: None }]
        );
        assert_eq!(
            plan("溪灯，帮我坐飞机去暴风城交任务，然后打几只怪，别再去跑尸"),
            [flight("暴风城"), TurnIn, Hunt]
        );
        assert_eq!(
            plan("飞到湖畔镇再去接任务然后击杀三只狼，再回去交任务"),
            [flight("湖畔镇"), Other, Hunt, TurnIn]
        );
        assert_eq!(plan("去附近杀怪，不要再交任务"), [Hunt]);
        assert_eq!(plan("去跑尸，再去附近杀怪"), [Corpse, Hunt]);
    }

    #[test]
    fn only_direct_commands_start_a_plan() {
        for line in [
            "狮鹫管理员",
            "施交管理员。",
            "在你后面。",
            "附近的狮鹫管理员",
            "帮我看看狮鹫管理员在哪",
            "他说去找狮鹫管理员",
            "别找施交管理员",
            "去找飞行管理员的路",
            "找一下狮鹫管理员的位置",
            "找狮鹫管理员有什么用",
            "去哪找飞行管理员",
            "去找狮鹫管理员很麻烦",
            "带我去狮鹫管理员那吗",
            "请问怎么找飞行管理员",
            "明天我要去坐飞机",
            "去机场坐飞机",
            "坐飞机需要带身份证吗",
            "坐飞机很快",
            "飞到暴风城要几分钟",
            "附近先别杀怪",
            "去附近杀怪太慢了",
            "去坐飞机的时候要带护照",
            "去交任务要去哪",
            "附近清几只怪比较好？",
            "你说，去附近杀怪。",
            "他说先去坐飞机再去交任务",
            "不要去交任务",
            "先别去坐飞机",
            "请问怎么坐飞机去暴风城",
            "可以帮我找找任务在哪吗",
            "湖畔镇",
        ] {
            assert_eq!(parse(line), None, "{line}");
            assert!(plan(line).is_empty(), "{line}");
        }
        assert!(plan("往前走").is_empty());
        assert!(plan("停下").is_empty());
    }

    #[test]
    fn a_pending_flight_needs_an_explicit_place() {
        for (text, place) in [
            ("暴风城", "暴风城"),
            ("去湖畔镇。", "湖畔镇"),
            ("飞到「藏宝海湾」吧", "藏宝海湾"),
            ("就去铁炉堡", "铁炉堡"),
            ("坐飞机去 Booty Bay", "Booty Bay"),
        ] {
            assert_eq!(destination_reply(text).as_deref(), Some(place), "{text}");
        }
        for text in [
            "狮鹫管理员",
            "施交管理员。",
            "双足飞龙管理员",
            "在你后面。",
            "就在右边",
            "找飞行管理员",
            "向后转",
            "去坐飞机",
            "随便",
            "随意吧",
            "取消",
            "不知道",
            "停下",
            "跳一下",
            "往前走",
            "坐飞机",
            "去杀怪",
            "去交任务",
            "飞到那里",
            "去最近的飞行点",
            "你决定",
            "都可以",
            "去哪里？",
            "算了",
            "好吧",
            "暴风城再去交任务",
            "123",
            "去湖畔镇吗？",
        ] {
            assert_eq!(destination_reply(text), None, "{text}");
        }
        for text in ["去坐飞机", "飞到那里", "坐飞机去最近的地方"] {
            assert_eq!(plan(text), [Flight { destination: None }], "{text}");
        }
    }
}
