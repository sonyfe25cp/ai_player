//! Route player speech and text. The vision model receives the original words,
//! including names, numbers and constraints. Never route OCR or model replies here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Stop,
    Move(Direction),
    Jump,
    NextTarget,
    Interact,
    Goal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
    TurnLeft,
    TurnRight,
    StrafeLeft,
    StrafeRight,
}

fn strip<'a>(s: &'a str, prefixes: &[&str]) -> &'a str {
    prefixes
        .iter()
        .find_map(|prefix| s.strip_prefix(prefix))
        .map(|tail| tail.trim_start_matches(['，', ',', '：', ':']))
        .unwrap_or(s)
}

// Match the entire action. A destination, duration or second step must
// stay attached to the original goal for the vision model.
fn movement(body: &str) -> Option<Direction> {
    let body = body.strip_suffix('吧').unwrap_or(body);
    let action = ["一下", "一小步", "一步", "一点点", "一点"]
        .iter()
        .find_map(|suffix| body.strip_suffix(suffix))
        .unwrap_or(body);
    Some(match action {
        "前进" | "向前走" | "往前走" | "朝前走" | "向前跑" | "往前跑" | "向前移动" | "往前移动" => {
            Direction::Forward
        }
        "后退" | "向后走" | "往后走" | "朝后走" | "向后退" | "往后退" | "向后移动" | "往后移动" => {
            Direction::Backward
        }
        "左转" | "向左转" | "往左转" => Direction::TurnLeft,
        "右转" | "向右转" | "往右转" => Direction::TurnRight,
        "左移" | "向左走" | "往左走" | "向左移" | "往左移" | "向左移动" | "往左移动"
        | "向左平移" | "往左平移" => Direction::StrafeLeft,
        "右移" | "向右走" | "往右走" | "向右移" | "往右移" | "向右移动" | "往右移动"
        | "向右平移" | "往右平移" => Direction::StrafeRight,
        _ => return None,
    })
}

/// Recognize single actions and the request form for open-ended goals.
/// "帮我" and "执行" are open-ended. A name or an overheard fragment by
/// itself does not authorize uploading a conversation to the vision model.
pub fn parse(utterance: &str) -> Option<Order> {
    let line: String = utterance.chars().filter(|c| !c.is_whitespace()).collect();
    let line = line
        .trim_end_matches(['。', '.', '！', '!'])
        .trim_start_matches(['，', ',', '：', ':']);
    let spoken = strip(line, &["哎呀", "哎", "诶", "欸", "唉", "喂", "嗯", "嘿"]);
    let body = strip(spoken, &["溪灯", "小溪"]);
    let filler_only = spoken != line && body == spoken;
    if body.starts_with("请问") {
        return None;
    }
    let request = strip(body, &["麻烦你", "请你", "请", "麻烦"]);
    let request = strip(request, &["帮我", "给我", "替我", "帮忙"]);
    let explicit =
        request != body || request.starts_with("控制角色") || request.starts_with("操作角色");
    // SenseVoice can render “哎，控制人物…” as “I控制人物…”.
    // Accept that spelling only immediately before a character prefix.
    let subject = strip(request, &["I", "i"]);
    let body = strip(
        subject,
        &[
            "控制人物",
            "控制角色",
            "操作人物",
            "操作角色",
            "让人物",
            "让角色",
            "控制我的人物",
            "控制我的角色",
        ],
    );
    if body.is_empty() || (subject != request && body == subject) {
        return None;
    }
    // A stop must be handled locally, even while another step is pending.
    if "停 停下 停一下 停止 停止操作 停止任务 停止执行 停止移动 停止攻击 停止施法 停止游戏操作 \
        别打了 别再打了 不要再打了 别走了 不用走了 不用了 取消任务 取消操作 取消指令 取消执行 \
        关闭游戏操作 急停 暂停 暂停操作 别动 先别动 停手 停下来 住手 停一停"
        .split_whitespace()
        .any(|s| s == body)
    {
        return Some(Order::Stop);
    }
    if body.contains(['?', '？']) || body.ends_with(['吗','呢','么'])
        || (explicit && (crate::assistant::focus::eligible(utterance)
            || ((body.starts_with("根据") || body.starts_with("结合"))
                && ["判断", "分析", "解释", "推断", "建议"].iter().any(|s| body.contains(s)))
            || ["判断", "分析", "解读", "读一下", "读出"].iter().any(|s| body.starts_with(s))))
        || "怎么 如何 为什么 能否 还是 好不好 多久 对不对 可不可以 行不行 是否 多少 有没有 能不能 什么 在哪里 是不是 该不该 要不要"
            .split_whitespace().any(|q|body.contains(q))
        || "别 不 先别 先不 请问 告诉我 说说 解释 分析一下 介绍 建议 攻击力 攻击速度 施法时间 施法速度 打开游戏操作 开启游戏操作 打个比方 打算 打电话 打字 先说"
            .split_whitespace().any(|q|body.starts_with(q))
    {return None}
    if let Some(direction) = movement(body) {
        return Some(Order::Move(direction));
    }
    // A hesitation alone must not turn ambient phrases like “嗯，去吃饭”
    // into permission to send an open-ended goal and a screenshot.
    if filler_only && !explicit && body == request {
        return None;
    }
    let goal = if body != subject {
        strip(body, &["一直", "持续"])
    } else {
        body
    };
    match body {
        "跳一下" | "跳跃" | "跳一跳" => Some(Order::Jump),
        "切换目标" | "下一个目标" | "切换到下一个目标" => Some(Order::NextTarget),
        "和目标互动" | "与目标互动" | "与目标交互" | "跟目标对话" => Some(Order::Interact),
        _ if explicit || "执行 去 把 先去 先把 继续 接着 跟着 跟随 护送 带我 沿着 沿路 顺着 \
                向前 向后 往前 往后 朝前 朝后 向左 向右 往左 往右 左转 右转 左移 右移 前进 后退 走 跑 移动 前往 靠近 回去 返回 回到 绕过 绕开 绕到 \
                寻找 找到 选中 攻击 击杀 击败 消灭 消除 清理 清掉 杀 打掉 打死 打败 打倒 再打 施放 释放 施法 使用 加血 治疗 \
                采集 采摘 收集 拾取 捡起 完成 做完 交任务 交付 接取 接任务 打开地图 打开任务日志 查看地图 查看任务日志"
                .split_whitespace().any(|prefix|goal.starts_with(prefix))
            || body.strip_prefix('打').and_then(|s|s.chars().next())
                .is_some_and(|c|c.is_ascii_digit()||"一二两三四五六七八九十百几".contains(c))
            || (body.starts_with('与') && ["互动","交互","对话","交谈"].iter().any(|verb|body.contains(verb))) => Some(Order::Goal),
        _=>None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_directions_are_single_steps_only_for_complete_requests() {
        for (text, direction) in [
            ("哎，控制人物往前走。", Direction::Forward),
            ("哎控制人物往前走", Direction::Forward),
            ("I控制人物往前走。", Direction::Forward),
            ("诶, 溪灯，请帮我控制角色，向前走一下！", Direction::Forward),
            ("向前走", Direction::Forward),
            ("往前走一步", Direction::Forward),
            ("嗯，后退一点。", Direction::Backward),
            ("麻烦你让人物往后走吧", Direction::Backward),
            ("向左转", Direction::TurnLeft),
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
            "去杀10个岩甲怪，然后回去交任务",
            "帮我守住风语岗，等巡逻队到达再撤回桥头",
            "把北边标记的三个装置都修好，再向营地里的哨兵复命",
            "去击败二十七只水晶兽",
            "溪灯，沿着石墙走到断桥另一端",
            "完成当前追踪的任务",
            "回去交任务",
            "施放一号技能",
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
    fn questions_negations_and_ambient_speech_do_not_arm_a_goal() {
        for line in [
            "",
            "今天还挺热",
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
