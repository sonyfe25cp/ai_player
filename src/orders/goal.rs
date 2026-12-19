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

fn starts(text: &str, prefixes: &str) -> bool {
    prefixes.split_whitespace().any(|p| text.starts_with(p))
}

fn contains(text: &str, words: &str) -> bool {
    words.split_whitespace().any(|word| text.contains(word))
}

const NEARBY: &str = "在附近 附近 周围 周边 这附近 就近 前面 身边 这里";

pub(super) fn non_directive(text: &str) -> bool {
    let action = strip(strip(text, "去 回去"), NEARBY);
    starts(
        action,
        "别 不要 不用 先别 先不 杀怪太慢 杀怪很慢 打怪太慢 打怪很慢",
    ) || (contains(text, "坐飞机 乘飞机 搭飞机 飞到 飞往 飞去")
        && (contains(
            text,
            "明天 昨天 后天 上次 机票 航班 登机 机场 行李 出差 旅游 身份证 护照 机舱 几分钟 多长时间 的时候 坐飞机很 坐飞机好 坐飞机太 坐飞机真 坐飞机要 坐飞机的",
        ) || text.ends_with("坐飞机了")))
}

// Return the actual words following the flight request, including an empty
// tail if the player asked to fly without naming a destination.
fn flight_tail(body: &str) -> Option<&str> {
    let body = strip(body, "去");
    let body = strip(body, "找飞行管理员 找飞行师 找狮鹫管理员");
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
        "沿着 沿路 顺着 朝着 走到 跑到 前往 走向 跑向 绕到 导航到 带我去 带我到",
    ) {
        return Some(Stage::Navigate);
    }
    let target = strip(action, NEARBY);
    if starts(
        target,
        "杀怪 打怪 刷怪 清怪 找怪打 击杀 击败 杀死 打死 消灭",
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
    flight_tail(body).is_some() || objective(body).is_some()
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
        || starts(
            &key,
            "随便 任意 随意 取消 停 暂停 算了 算啦 再说 先别 先不 你 我 帮我 找 去 到 飞到 飞去 飞往 坐飞机 等会 等下 晚点 先等",
        )
        || contains(
            &key,
            "哪 目的地 最近 附近 任务 那里 这里 那边 这边 那儿 这儿 随便 都行 等等 之后 然后 再去 地方 或者 飞行点 飞行管理员",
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
        .map(|(stage, _)| stage)
        .collect()
}

// Keep quantities and explicit names scoped to the clause that authorized them.
pub(crate) fn scoped_plan(text: &str) -> Vec<(Stage, String)> {
    if parse(text) != Some(Order::Goal) {
        return Vec::new();
    }
    let mut stages = Vec::new();
    let mut clauses = Vec::new();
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
            let previous = stages.len();
            if let Some(Stage::Flight {
                destination: slot @ None,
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
                stages.push(Stage::Flight { destination });
                if turn_in.is_some() {
                    stages.push(Stage::TurnIn);
                }
            } else if let Some(stage) = objective(action) {
                stages.push(stage);
            } else if !matches!(stages.last(), Some(Stage::Other))
                && (stages.is_empty()
                    || super::is_goal(action, req.conversational)
                    || super::movement(action).is_some())
            {
                // General steps share one pilot pass over the full instruction.
                stages.push(Stage::Other);
            }
            for _ in previous..stages.len() {
                clauses.push(part.to_owned());
            }
        }
    }
    if stages.is_empty() {
        stages.push(Stage::Other);
        clauses.push(text.to_owned());
    }
    stages.into_iter().zip(clauses).collect()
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
