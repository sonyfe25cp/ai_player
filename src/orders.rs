//! Route player speech and text. The vision model receives the original words,
//! including names, numbers and constraints. Never route OCR or model replies here.
pub mod goal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Stop,
    Move(Direction),
    Jump,
    NextTarget,
    Interact,
    Map,
    Journal,
    Attack,
    ClickMaster(&'static str),
    ClickTarget { right: bool },
    // The desktop must resolve this against a recent player request.
    ClickAgain,
    Cast(u8),
    Goal,
}

/// Only commands can reach the executor. Clarifications stay local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameRequest {
    Command(Order),
    Status,
    SkillSlotNeeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
    TurnLeft,
    TurnRight,
    TurnAround,
    StrafeLeft,
    StrafeRight,
}

fn strip<'a>(s: &'a str, prefixes: &str) -> &'a str {
    prefixes
        .split_whitespace()
        .find_map(|prefix| s.strip_prefix(prefix))
        .map(|tail| tail.trim_start_matches(['，', ',', '：', ':', '。', '.', '！', '!']))
        .unwrap_or(s)
}

fn normalized(utterance: &str) -> String {
    utterance
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

struct Request<'a> {
    body: &'a str,
    explicit: bool,
    conversational: bool,
}

const MODIFIERS: &str = "现在 马上 立刻 立即 尽快 赶快 赶紧 快点儿 快点 快 直接 稍微";
const ON_BEHALF: &str = "帮我 给我 代替我 替我 代我 帮忙";
const CHARACTER: &str = "控制人物 控制角色 操作人物 操作角色 让人物 让角色 控制我的人物 控制我的角色 操作我的人物 操作我的角色";

// Only consume known lead-ins, never search a transcript for a command.
// This keeps e.g. “他说，快去找尸体” out of the input path.
fn request(line: &str) -> Request<'_> {
    let mut body = line
        .trim_end_matches(['。', '.', '！', '!'])
        .trim_start_matches(['，', ',', '：', ':']);
    let mut explicit = false;
    let mut conversational = false;
    loop {
        let before = body;
        // SenseVoice sometimes drops the K in “OK，已经可以了”.
        body = strip(
            body,
            "哎呀 哎 诶 欸 唉 喂 嗯 嘿 哦 ok o已经可以了 o， o, 好的 好了 好吧 已经可以了 可以了 行了",
        );
        body = strip(body, "你来 你 可以");
        body = strip(body, MODIFIERS);
        conversational |= body != before;
        body = strip(body, "溪灯 小溪");
        if body.starts_with("请问") {
            break;
        }
        let action = strip(strip(body, "麻烦你 请你 请 麻烦"), ON_BEHALF);
        explicit |= action != body;
        body = action;
        if body == before {
            break;
        }
    }
    Request {
        body,
        explicit,
        conversational,
    }
}

// The desktop can answer permission statements and ability questions
// from the actual switches without sending a key.
fn control_only(request: &Request<'_>) -> bool {
    let body = request
        .body
        .trim_end_matches(['？', '?', '吗', '嘛', '呢', '么', '了', '吧', '啊', '呀']);
    let body = strip(body, "请问 我允许你 允许你 我授权你 授权你");
    let question = strip(body, "你现在 你");
    let body = strip(question, "可不可以 能不能 能否 可以 能 会不会 会");
    let asks_ability = body != question
        || ((request.explicit || request.conversational)
            && request.body.ends_with(['？', '?', '吗', '嘛', '呢', '么']));
    let subject = strip(body, ON_BEHALF);
    let body = strip(subject, CHARACTER);
    if body.is_empty() && body != subject {
        return true;
    }
    if asks_ability && movement(body).is_some() {
        return true;
    }
    let target = strip(body, "移动一下 动一下 移动 操控 控制 操作 接管");
    target != body
        && matches!(
            target,
            "" | "游戏" | "角色" | "人物" | "我的角色" | "我的人物" | "游戏角色" | "游戏人物"
        )
}

const TURN_AROUND: &str = "向后转身 向后转一下 向后转 往后转身 往后转一下 往后转 转一下身 转个身 转身一下 转身 转过身去 转过身";

// Match the entire action. A destination, duration or second step must
// stay attached to the original goal for the vision model.
fn movement(body: &str) -> Option<Direction> {
    // A request to turn around is a single bounded key hold. Never infer a
    // turn from a relative location ("在你后面") or discard a following goal.
    if TURN_AROUND.split_whitespace().any(|s| body == s) {
        return Some(Direction::TurnAround);
    }
    let action = [
        "一下",
        "一小步",
        "一步",
        "一点点",
        "一点儿",
        "一点",
        "点儿",
        "点",
    ]
    .iter()
    .find_map(|suffix| body.strip_suffix(suffix))
    .unwrap_or(body);
    Some(match action {
        "前进" | "往前" | "向前" | "向前走" | "往前走" | "朝前走" | "向前跑" | "往前跑"
        | "向前移动" | "往前移动" => Direction::Forward,
        "后退" | "往后" | "向后" | "向后走" | "往后走" | "朝后走" | "向后退" | "往后退"
        | "向后移动" | "往后移动" => Direction::Backward,
        "左转" | "向左转" | "往左转" => Direction::TurnLeft,
        "右转" | "向右转" | "往右转" => Direction::TurnRight,
        "左移" | "向左走" | "往左走" | "向左移" | "往左移" | "向左移动" | "往左移动"
        | "向左平移" | "往左平移" => Direction::StrafeLeft,
        "右移" | "向右走" | "往右走" | "向右移" | "往右移" | "向右移动" | "往右移动"
        | "向右平移" | "往右平移" => Direction::StrafeRight,
        _ => return None,
    })
}

// Require both an action verb and the whole skill phrase. In particular,
// “按按” is one spoken request, and “技能2” alone is not an instruction.
fn skill_request(body: &str) -> Option<GameRequest> {
    let target = strip(body, "使用 施放 释放 用 放 按一按 按按 按");
    if target == body {
        return None;
    }
    let target = strip(target, "一下");
    let target = target.strip_suffix("一下").unwrap_or(target);
    let number = target
        .strip_prefix("技能")
        .or_else(|| target.strip_suffix("技能"))?;
    // “第二个技能” identifies a slot, “两个技能” is only a count.
    let number = if let Some(ordinal) = number.strip_prefix('第') {
        ordinal.strip_suffix(['号', '格', '个']).unwrap_or(ordinal)
    } else if number.ends_with('个') {
        return Some(GameRequest::SkillSlotNeeded);
    } else {
        number.strip_suffix(['号', '格']).unwrap_or(number)
    };
    let slot = match number {
        "1" | "一" => 1,
        "2" | "二" | "两" => 2,
        "3" | "三" => 3,
        "4" | "四" => 4,
        "5" | "五" => 5,
        "6" | "六" => 6,
        "7" | "七" => 7,
        "8" | "八" => 8,
        "9" | "九" => 9,
        "10" | "十" | "0" | "零" => 10,
        // Never turn missing or out-of-range numbers into an open-ended goal.
        "" | "了" => return Some(GameRequest::SkillSlotNeeded),
        s if s
            .chars()
            .all(|c| c.is_numeric() || "零一二两三四五六七八九十百".contains(c)) =>
        {
            return Some(GameRequest::SkillSlotNeeded);
        }
        _ => return None,
    };
    Some(GameRequest::Command(Order::Cast(slot)))
}

/// Recognize single actions and the request form for open-ended goals.
/// "帮我" and "执行" are open-ended. A name or an overheard fragment by
/// itself does not authorize uploading a conversation to the vision model.
pub fn parse(utterance: &str) -> Option<Order> {
    match classify(utterance)? {
        GameRequest::Command(order) => Some(order),
        GameRequest::Status | GameRequest::SkillSlotNeeded => None,
    }
}

pub fn classify(utterance: &str) -> Option<GameRequest> {
    let line = normalized(utterance);
    classify_line(utterance, &line, false).map(|(request, _)| request)
}

/// The desktop can use configured bindings for these one-step goals.
/// Keep their general-goal interpretation for CLI planning and replay.
pub fn classify_desktop(utterance: &str) -> Option<GameRequest> {
    let line = normalized(utterance);
    classify_line(utterance, &line, true).map(|(request, _)| request)
}

fn direct_key(single: &str) -> Option<Order> {
    Some(match single {
        "打开地图" | "打开一下地图" | "打开世界地图" | "打开大地图" | "调出地图" | "按地图键"
        | "按一下地图键" => Order::Map,
        "打开任务日志"
        | "打开一下任务日志"
        | "调出任务日志"
        | "按任务日志键"
        | "按一下任务日志键" => Order::Journal,
        "攻击当前目标"
        | "攻击一下当前目标"
        | "攻击当前目标一下"
        | "攻击选中的目标"
        | "攻击一下"
        | "按攻击键"
        | "按一下攻击键" => Order::Attack,
        _ => return None,
    })
}

/// Return only the name the player supplied in a direct flight-master click.
/// Preserve ASR spellings for the desktop's independent name check.
pub fn master_click_name(utterance: &str) -> Option<String> {
    let line = normalized(utterance);
    let (GameRequest::Command(Order::ClickMaster(_)), name) =
        classify_line(utterance, &line, true)?
    else {
        return None;
    };
    name.map(str::to_owned)
}

/// A generic click needs a player-supplied name or title for a local match.
/// “这个 NPC” alone does not identify one.
pub fn click_target(utterance: &str) -> Option<String> {
    let line = normalized(utterance);
    let (GameRequest::Command(Order::ClickTarget { .. }), target) =
        classify_line(utterance, &line, true)?
    else {
        return None;
    };
    target.map(str::to_owned)
}

fn classify_line<'a>(
    utterance: &str,
    line: &'a str,
    desktop: bool,
) -> Option<(GameRequest, Option<&'a str>)> {
    let request = request(line);
    if control_only(&request) {
        return Some((GameRequest::Status, None));
    }
    // SenseVoice can render “哎，控制人物…” as “I控制人物…”.
    // Accept that spelling only immediately before a character prefix.
    let subject = strip(request.body, "i");
    let body = strip(subject, CHARACTER);
    let explicit = request.explicit || body != subject;
    if body.is_empty() || (subject != request.body && body == subject) {
        return None;
    }
    let body = strip(body, MODIFIERS);
    let body = body.trim_end_matches(['吧', '呀', '啊', '啦']);
    // A stop must be handled locally, even while another step is pending.
    if "停 停下 停一下 停止 停止操作 停止任务 停止执行 停止移动 停止攻击 停止施法 停止游戏操作 \
        别打了 别再打了 不要再打了 别走了 不用走了 不用了 取消任务 取消操作 取消指令 取消执行 \
        关闭游戏操作 急停 暂停 暂停操作 别动 别动了 先别动 先停 先停下 先停一下 停手 停下来 住手 停一停 \
        别再走了 别跑了 不要动了 停停 停停停"
        .split_whitespace()
        .any(|s| s == body)
    {
        return Some((GameRequest::Command(Order::Stop), None));
    }
    let single = strip(body, "再 先");
    if non_command(single) || (explicit && crate::assistant::focus::eligible(utterance)) {
        return None;
    }
    if desktop && let Some(order) = direct_key(single) {
        return Some((GameRequest::Command(order), None));
    }
    if let Some(skill) = skill_request(single) {
        return Some((skill, None));
    }
    if let Some(direction) = movement(single) {
        return Some((GameRequest::Command(Order::Move(direction)), None));
    }
    if let Some(target) = goal::click_object(single) {
        let (order, name) = goal::click_order(single, target)?;
        return Some((GameRequest::Command(order), name));
    }
    let order = match single {
        "跳" | "跳一下" | "跳跃" | "跳一跳" => Order::Jump,
        "切换目标"
        | "下一个目标"
        | "切换到下一个目标"
        | "选下一个目标"
        | "换个目标"
        | "切个目标" => Order::NextTarget,
        "和目标互动"
        | "与目标互动"
        | "与目标交互"
        | "跟目标对话"
        | "跟目标互动"
        | "与目标互动一下"
        | "和目标对话" => Order::Interact,
        _ if explicit || body.starts_with("再打") || is_goal(single, request.conversational) => {
            Order::Goal
        }
        _ => return None,
    };
    Some((GameRequest::Command(order), None))
}

fn non_command(body: &str) -> bool {
    const QUESTIONS: &str = "怎么 如何 为什么 能否 还是 好不好 多久 对不对 可不可以 行不行 是否 多少 有没有 能不能 什么 哪儿 哪里 在哪 是不是 该不该 要不要 去不去 去哪 飞哪 坐不坐";
    const EXCLUDED: &str = "别 不 请问 告诉我 说 解释 分析 判断 解读 介绍 建议 看看 看一下 看下 读一下 读出 讲讲 复述 他说 她说 你说 \
        查一下 查查 查一查 查询 搜一下 搜索 推荐 讲解 翻译 算一下 总结 列出 带我了解 \
        攻击力 攻击速度 移动速度 移动键 施法时间 施法速度 打开游戏操作 开启游戏操作 打个比方 打算 打电话 打字 \
        去吃饭 去睡觉 去上班 去上学 去洗澡 去上厕所 去休息 去机场 去赶飞机";
    body.is_empty()
        || body.contains(['?', '？'])
        || body.ends_with(['吗', '呢', '么', '嘛'])
        || QUESTIONS.split_whitespace().any(|q| body.contains(q))
        || EXCLUDED.split_whitespace().any(|q| body.starts_with(q))
        || goal::non_directive(body)
        || ((body.starts_with("根据") || body.starts_with("结合"))
            && ["判断", "分析", "解释", "推断", "建议"]
                .iter()
                .any(|s| body.contains(s)))
}

fn is_goal(body: &str, conversational: bool) -> bool {
    // After a spoken lead-in, don't treat ambiguous fragments such as
    // “哎，走了” as goals. A destination after “去” remains open-ended.
    let goal = strip(body, "一直 持续");
    const VERBS: &str = "执行 继续 接着 跟着 跟随 护送 带我 沿着 沿路 顺着 朝着 \
        向前 向后 往前 往后 朝前 朝后 向左 向右 往左 往右 左转 右转 左移 右移 前进 后退 走到 跑到 走向 跑向 走过去 跑过去 移动 前往 靠近 回去 返回 回到 绕过 绕开 绕到 \
        找尸体 找我的尸体 找回尸体 找一下尸体 找npc 找任务 跑尸 复活 跳一下 跳跃 跳一跳 切换目标 下一个目标 换个目标 切个目标 和目标 跟目标 \
        寻找 找到 选中 攻击 击杀 击败 消灭 消除 清理 清掉 杀 打掉 打死 打败 打倒 打怪 施放 释放 施法 使用 加血 治疗 \
        采集 采摘 收集 拾取 捡起 完成 做完 交任务 交付 接取 接任务 打开地图 打开任务日志 查看地图 查看任务日志";
    (!conversational && body.starts_with(['走', '跑']))
        || goal.starts_with('把')
        || goal.strip_prefix('去').is_some_and(|dest| !dest.is_empty())
        || VERBS
            .split_whitespace()
            .any(|prefix| goal.starts_with(prefix))
        || goal::starts_goal(goal)
        || goal
            .strip_prefix('打')
            .and_then(|s| s.chars().next())
            .is_some_and(|c| c.is_ascii_digit() || "一二两三四五六七八九十百几".contains(c))
        || (goal.starts_with('与')
            && ["互动", "交互", "对话", "交谈"]
                .iter()
                .any(|verb| goal.contains(verb)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_directions_are_single_steps_only_for_complete_requests() {
        for (text, direction) in [
            ("你可以替我往前走。", Direction::Forward),
            ("你来操作角色，往前走。", Direction::Forward),
            ("OK，已经可以了，快点再往前走一点吧！", Direction::Forward),
            (
                "溪灯，现在请你帮我控制角色，赶紧右转。",
                Direction::TurnRight,
            ),
            ("立刻向后退点儿", Direction::Backward),
            ("哎，控制人物往前走。", Direction::Forward),
            ("哎控制人物往前走", Direction::Forward),
            ("I控制人物往前走。", Direction::Forward),
            ("诶, 溪灯，请帮我控制角色，向前走一下！", Direction::Forward),
            ("向前走", Direction::Forward),
            ("往前走一步", Direction::Forward),
            ("嗯，后退一点。", Direction::Backward),
            ("麻烦你让人物往后走吧", Direction::Backward),
            ("向左转", Direction::TurnLeft),
            ("向后转。", Direction::TurnAround),
            ("请你控制人物往后转一下", Direction::TurnAround),
            ("转身", Direction::TurnAround),
            ("转个身吧", Direction::TurnAround),
            ("操作人物往右转一下", Direction::TurnRight),
            ("往左走", Direction::StrafeLeft),
            ("小溪，控制我的角色向右平移", Direction::StrafeRight),
        ] {
            assert_eq!(parse(text), Some(Order::Move(direction)), "{text}");
        }
    }

    #[test]
    fn goals_are_not_limited_to_a_quest_list_or_a_fixed_count() {
        for line in [
            "OK已经可以了，快去找尸体。",
            "O已经可以了，快去找尸体。",
            "o k，已经可以了。赶紧跑尸吧！",
            "已经可以了快去找我的尸体",
            "快去找旅店老板",
            "赶紧去桥头",
            "快去拿任务物品",
            "再打两只怪",
            "快把前面那只怪清掉",
            "找尸体",
            "快点去复活",
            "你可以帮我去找尸体，先别点复活",
            "现在往前走三秒",
            "快点往前走到路口，再向左转",
            "先跳一下再往前走",
            "马上切换目标然后攻击",
            "直接跟目标对话，然后回到路口",
            "去杀10个岩甲怪，然后回去交任务",
            "帮我守住风语岗，等巡逻队到达再撤回桥头",
            "把北边标记的三个装置都修好，再向营地里的哨兵复命",
            "去击败二十七只水晶兽",
            "溪灯，沿着石墙走到断桥另一端",
            "完成当前追踪的任务",
            "回去交任务",
            "施放一号技能，然后后退",
            "施放火球术",
            "执行：在红色旗帜附近等商队经过",
            "请替我收集 37 枚符文，只打挡路的怪",
            "哎，控制人物往前走到路口，然后左转。",
            "控制角色一直往前走",
            "控制人物一直往前走",
            "操作角色朝前走三秒",
            "控制角色左移两秒",
            "控制角色守住桥头",
            "向前走三秒",
            "向左转九十度",
            "向后转再去找狮鹫管理员",
            "攻击当前目标",
            "走到门口",
            "打死两只飞蛾",
            "打 37 只飞蛾",
            "沿着小路走到桥头，避开旁边的敌人",
            "帮我在下一个岔口拐弯，再等队友会合",
            "帮我守住石碑，直到护送的人离开",
        ] {
            assert_eq!(parse(line), Some(Order::Goal), "{line}");
        }
    }

    #[test]
    fn desktop_bindings_only_replace_complete_single_step_goals() {
        for (text, order) in [
            ("打开地图", Order::Map),
            ("溪灯，帮我打开一下地图。", Order::Map),
            ("请按一下地图键", Order::Map),
            ("帮我打开任务日志", Order::Journal),
            ("调出任务日志", Order::Journal),
            ("攻击当前目标。", Order::Attack),
            ("按攻击键", Order::Attack),
            ("请再按一下攻击键吧", Order::Attack),
        ] {
            assert_eq!(
                classify_desktop(text),
                Some(GameRequest::Command(order)),
                "{text}"
            );
        }
        for text in [
            "打开地图",
            "打开任务日志",
            "帮我打开任务日志",
            "攻击当前目标",
        ] {
            assert_eq!(parse(text), Some(Order::Goal), "{text}");
            assert_eq!(
                classify(text),
                Some(GameRequest::Command(Order::Goal)),
                "{text}"
            );
        }
        for text in [
            "如何打开地图",
            "请问怎么打开任务日志",
            "不要攻击当前目标",
            "帮我看看任务日志",
            "你说按攻击键",
            "攻击当前目标吗？",
        ] {
            assert_eq!(classify_desktop(text), None, "{text}");
        }
        for text in [
            "去攻击当前目标",
            "一直攻击当前目标",
            "攻击当前目标再后退",
            "打开地图，然后往前走",
            "帮我打开任务日志看看任务目标",
        ] {
            assert_eq!(
                classify_desktop(text),
                Some(GameRequest::Command(Order::Goal)),
                "{text}"
            );
        }
    }

    #[test]
    fn clicks_keep_names_and_never_infer_a_fare_or_a_retry_target() {
        for (text, role, name) in [
            (
                "右键点击杜假尔朗德瑞克施救管理员。",
                "狮鹫管理员",
                Some("杜假尔朗德瑞克"),
            ),
            (
                "溪灯，请帮我右键点击那位狮鹫管理员杜加尔·朗德瑞克。",
                "狮鹫管理员",
                Some("杜加尔·朗德瑞克"),
            ),
            (
                "右键点杜加尔·朗德瑞克 <狮鹫管理员>",
                "狮鹫管理员",
                Some("杜加尔·朗德瑞克"),
            ),
            ("右击前面的这个施交管理员", "狮鹫管理员", None),
            ("点击一下飞行师", "飞行管理员", None),
            ("与那个双足飞龙管理员互动", "双足飞龙管理员", None),
            ("跟角鹰兽管理员对话", "角鹰兽管理员", None),
        ] {
            assert_eq!(parse(text), Some(Order::ClickMaster(role)), "{text}");
            assert_eq!(master_click_name(text).as_deref(), name, "{text}");
            assert!(goal::plan(text).is_empty());
        }
        for text in ["你点呀。", "再点一下", "请你点一次吧", "右键点击。"] {
            assert_eq!(parse(text), Some(Order::ClickAgain), "{text}");
            assert_eq!(master_click_name(text), None);
        }
        for (text, right, target) in [
            ("右键点击杜假尔朗德瑞克。", true, Some("杜假尔朗德瑞克")),
            ("点击杜加尔·朗德瑞克", false, Some("杜加尔·朗德瑞克")),
            ("右击这个 NPC", true, None),
            ("点一下旅店老板", false, Some("旅店老板")),
            ("与铁匠互动", true, Some("铁匠")),
            ("跟杜加尔对话", true, Some("杜加尔")),
            ("请你左键点击狮鹫管理员", false, Some("狮鹫管理员")),
            ("左键点击杜加尔施救管理员", false, Some("杜加尔")),
            ("用鼠标左键点击 NPC 加尔", false, Some("加尔")),
        ] {
            assert_eq!(parse(text), Some(Order::ClickTarget { right }), "{text}");
            assert_eq!(click_target(text).as_deref(), target, "{text}");
            assert_eq!(master_click_name(text), None);
        }
        for text in [
            "右键点击狮鹫管理员，然后坐飞机去湖畔镇",
            "点击施救管理员再去交任务",
        ] {
            assert_eq!(parse(text), Some(Order::Goal), "{text}");
            assert_eq!(master_click_name(text), None);
        }
    }

    #[test]
    fn click_questions_and_non_npc_phrases_do_not_send_a_right_click() {
        for text in [
            "左键点击",
            "左键右键点击狮鹫管理员",
            "你说右键点击施救管理员",
            "你点呀？",
            "不要右键点击狮鹫管理员",
            "你先别点那个NPC",
            "右键点击杜假尔朗德瑞克施救管理员吗",
            "右键点击狮鹫管理员会怎么样",
            "能不能点击飞行管理员",
            "点击狮鹫管理员的位置",
            "点击飞行管理员旁边的玩家",
            "右键点击狮鹫管理员和双足飞龙管理员",
            "点个赞",
            "帮我点个赞",
            "点菜",
            "点击链接",
            "点击这里查看",
            "右键点击后没有反应",
            "点一下这个按钮",
        ] {
            assert_eq!(parse(text), None, "{text}");
            assert_eq!(master_click_name(text), None, "{text}");
        }
    }

    #[test]
    fn only_complete_numbered_skill_requests_press_one_key() {
        for (text, slot) in [
            ("用技能2。", 2),
            ("按按技能2。", 2),
            ("按一下技能二", 2),
            ("溪灯，帮我释放第二个技能吧！", 2),
            ("施放一号技能", 1),
            ("放3技能", 3),
            ("再用一下技能 4", 4),
            ("使用第十格技能", 10),
            ("放技能0", 10),
        ] {
            assert_eq!(parse(text), Some(Order::Cast(slot)), "{text}");
        }
        for text in [
            "放技能了。",
            "使用技能",
            "请释放技能11",
            "帮我按十二号技能",
            "放两个技能",
        ] {
            assert_eq!(classify(text), Some(GameRequest::SkillSlotNeeded), "{text}");
            assert_eq!(parse(text), None, "{text}");
        }
        for text in [
            "技能2",
            "2",
            "按2",
            "不要用技能2",
            "他说用技能2。",
            "按按技能2吗？",
            "使用技能2要多久",
            "怎么放二技能",
            "用技能2了",
            "用技能2还是3",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn permission_and_capability_are_not_executable_actions() {
        for line in [
            "你可以替我移动。",
            "你可以帮我移动一下吗？",
            "我允许你操作我的角色",
            "你可以帮我操作角色吗？",
            "你能帮我往前走吗",
            "你可以帮我往前走吗？",
            "你现在能不能替我移动人物？",
            "请帮我控制角色移动。",
            "你能控制角色往前走吗？",
            "请问你能控制角色吗",
            "溪灯，你能代替我操作游戏吗？",
            "已经可以了，你可以替我移动了。",
            "帮我控制人物",
        ] {
            assert_eq!(classify(line), Some(GameRequest::Status), "{line}");
            assert_eq!(parse(line), None, "{line}");
        }
        for line in [
            "开启游戏操作",
            "你不要替我移动。",
            "他说你可以替我移动。",
            "你可以替我移动到桥头。",
            "赶紧去找尸体。",
            "你可以帮我看看角色等级吗？",
        ] {
            assert_ne!(classify(line), Some(GameRequest::Status), "{line}");
        }
    }

    #[test]
    fn urgent_single_actions_do_not_need_a_vision_decision() {
        for (line, order) in [
            ("OK，快点跳一下吧！", Order::Jump),
            ("请你马上换个目标", Order::NextTarget),
            ("现在帮我跟目标互动", Order::Interact),
            ("快停下来！", Order::Stop),
            ("溪灯，赶紧停止操作。", Order::Stop),
        ] {
            assert_eq!(parse(line), Some(order), "{line}");
        }
    }

    #[test]
    fn questions_negations_and_ambient_speech_do_not_arm_a_goal() {
        for line in [
            "",
            "今天还挺热",
            "OK，已经可以了。",
            "快去吃饭",
            "不要向后转",
            "向后转吗？",
            "他说转身",
            "在你后面。",
            "你可以走了。",
            "现在移动速度太慢了",
            "OK，已经可以了，别去找尸体。",
            "你先别帮我往前走。",
            "他说，快去找尸体。",
            "你说，往前走",
            "帮我复述一下“往前走”。",
            "你可以告诉我怎么跑尸吗",
            "攻击力不够",
            "帮我看看这个任务",
            "你说快去找尸体。",
            "能不能帮我往前走",
            "快去找尸体吗？",
            "你可以帮我看看尸体在哪",
            "请你帮我查一下任务攻略",
            "你给我推荐个练级地点",
            "跑尸要多久",
            "帮我看看任务追踪",
            "这段话只在本机",
            "哎，控制人物。",
            "哎，控制人物不要往前走。",
            "请帮我控制角色先别往前走",
            "哎，控制人物往前走吗？",
            "控制人物怎么往前走",
            "控制角色往前走还是后退",
            "他说，控制人物往前走。",
            "I往前走",
            "I，去吃饭",
            "嗯，去吃饭",
            "哎，走了",
            "不要向前走",
            "不要回去交任务",
            "向前走吗",
            "怎么回去交任务",
            "帮我分析一下这段剧情",
            "请根据本人头像、资源条和技能栏，判断我当前职业，说明依据，并给一条单人练级建议。",
            "请读一下我现在几级",
            "请看看我在哪张地图",
            "向前走好不好",
            "施放一号技能要多久",
            "向前走还是向后走",
            "攻击力是多少",
            "开启游戏操作",
            "溪灯，今天天气真好",
            "打个比方",
            "先说一下这段历史",
            "请问这里有宝箱吗",
            "溪灯",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
        for line in [
            "溪灯，请停止操作！",
            "先别动",
            "停止移动",
            "哎，控制人物停止移动。",
            "停一下",
            "别走了",
            "不要再打了",
            "停止施法",
        ] {
            assert_eq!(parse(line), Some(Order::Stop), "{line}");
        }
        assert_eq!(parse("跳一下"), Some(Order::Jump));
        assert_eq!(parse("跟目标对话"), Some(Order::Interact));
    }
}
