//! The examples are machine-readable steps. Stage availability always comes
//! from the same Plan as the desktop, and is independent of example values.
use azeroth_companion::game::{Plan, skills};
use serde_json::{Value, json};

pub fn catalog(plan: Option<&Plan>) -> Value {
    let allowed = plan.map(Plan::allowed_actions);
    let action = |example: Value, summary: &str, parameters: &str, when: &str, verify: &str| {
        let name = example["action"].as_str().expect("example has an action");
        json!({
            "name":name, "summary":summary, "parameters":parameters,
            "when":when, "verify":verify, "example":example,
            "allowed":allowed.as_ref().map(|names| names.contains(&name)),
        })
    };
    let scene_area = "整数 x 120–820、y 180–760，按完整截图宽高分别归一化至 0–1000";
    let target_change = "新观测的 target 非空且与动作前不同，再核对是否为委托目标。";
    let dialog_change = "新观测的 dialog 非空且与动作前不同。面板未变时禁止连续重复互动。";
    let kill =
        "击杀看同名 kill 新提示或 tracker 增量，目标消失不能证明击杀。指定累计量要连续两帧核对。";
    let actions = [
        action(
            json!({"action":"move","key":"W","ms":400}),
            "短按方向键",
            "key 为 W 前进、S 后退、A 左转、D 右转、Q 左移、E 右移。ms 为 100–800 的整数",
            "转弯、平移或短距离调整。开阔直路有可跟踪的地面路标时优先用 approach。",
            "对照地标判断位移。导航到达需连续两帧 zone 匹配目的地，跑尸等 resurrect 为 true。",
        ),
        action(
            json!({"action":"approach","x":500,"y":420}),
            "本机持续按住 W 接近地面路标，必要时用 A/D 微调，不点击",
            "整数 x 390–610、y 300–530，按完整截图宽高分别归一化至 0–1000",
            "直路安全且无遮挡时，选清晰、静止、有纹理的地面标记，如 NPC 脚边的石板角。避开姓名板、天空、界面、自身和移动单位。",
            "接近、跟丢、受阻、有风险或满 6 秒时松键。停下后用新观测核实，导航仍需两次地名匹配。",
        ),
        action(
            json!({"action":"jump"}),
            "跳跃",
            "无",
            "确认有可跨越的低矮障碍且落点安全。",
            "用新画面确认越障，未见进展时换路线。",
        ),
        action(
            json!({"action":"map"}),
            "切换地图",
            "无",
            "需要核对位置、路线或尸体标记。",
            "观察地图开关和位置，核对完用同一动作关闭。",
        ),
        action(
            json!({"action":"journal"}),
            "切换任务日志",
            "无",
            "需要核对标题、进度或交付地点。",
            "确认日志内容后关闭。追踪计数达标不能证明已交付。",
        ),
        action(
            json!({"action":"target"}),
            "按本机配置选中目标",
            "无",
            "需要选中或重新核对相关目标。",
            target_change,
        ),
        action(
            json!({"action":"point","x":500,"y":420}),
            "点击选中场景目标",
            scene_area,
            "只选画面中清晰可见的相关目标，禁止点界面、地面、航点或玩家。",
            target_change,
        ),
        action(
            json!({"action":"attack"}),
            "使用攻击键",
            "无",
            "已确认委托相关、敌对、存活的非玩家目标，且在攻击范围内。",
            kill,
        ),
        action(
            json!({"action":"cast","slot":1}),
            "使用授权技能槽",
            "slot 为 1–10 的整数，第 10 格对应数字键 0",
            "已确认技能效果、资源和目标，禁止猜测键位。",
            kill,
        ),
        action(
            json!({"action":"interact"}),
            "用互动键与目标互动",
            "无",
            "目标已核实且在互动范围内。",
            dialog_change,
        ),
        action(
            json!({"action":"npc","x":500,"y":420}),
            "右键场景中的友方 NPC",
            scene_area,
            "仅交任务或乘机，确认是交付人或飞行管理员，禁止点界面、玩家或地面。",
            dialog_change,
        ),
        action(
            json!({"action":"dialog","title":"雾中回音","button":"complete"}),
            "操作已打开的任务面板",
            "title 为完整单行任务名，1–64 字，含文字或数字，不能以 / 开头。button 为 quest 选任务、continue 继续、accept 接受、complete 完成",
            "标题与委托及面板一致。交付可选 quest/continue/complete，明确接取可选 quest/accept。可选奖励交还玩家。",
            "逐步核对同名面板及按钮。complete 后只等待新增的同名 quest_completed，禁止重交。",
        ),
        action(
            json!({"action":"flight_service"}),
            "选择飞行服务",
            "无",
            "已确认是飞行管理员对话，航线图尚未打开。",
            "以新画面确认航线图已打开，禁止重复点击。",
        ),
        action(
            json!({"action":"flight_ready"}),
            "暂停并等玩家补充站名",
            "无",
            "航线图已开、未指定站名且允许乘机。",
            "收到明确站名后再核对航点。回放中使用 destination 事件补充。",
        ),
        action(
            json!({"action":"flight","destination":"湖畔镇","x":300,"y":400}),
            "核对并选择航点",
            "destination 为单行站名，1–48 字，含文字或数字。坐标按完整截图归一化，整数 x 25–900、y 65–915",
            "允许付费且已确认解锁的指定站点。站名须与委托一致，桌面端悬停复核。",
            "点击后禁止重购。先见 airborne=true，再见 airborne=false 且 zone 匹配目的站。",
        ),
        action(
            json!({"action":"airborne"}),
            "飞行途中只观察",
            "无",
            "已选择航点并确认起飞。",
            "等待 airborne=false 且 zone 匹配目的站。",
        ),
        action(
            json!({"action":"wait"}),
            "等待新观测，不输入",
            "无",
            "有已知变化正在发生，如交付提示尚未刷新。",
            "检查新一帧证据，沿用之前的动作结果。持续无进展时停止。",
        ),
        action(
            json!({"action":"done","reason":"已看到同名交付提示"}),
            "报告当前阶段完成",
            "reason 为 1–100 字的单行证据",
            "仅在 allowed_actions 含 done 且本阶段有完成证据时使用。",
            "本机确认后才推进阶段。仅有报告而缺少本机证据时回放结果为 uncertain。",
        ),
        action(
            json!({"action":"stop","reason":"需要玩家选择奖励"}),
            "停止并交还玩家",
            "reason 为 1–100 字的单行受阻原因",
            "委托不清、出现风险、需要玩家选择或持续无进展。",
            "终止后不再追加回放事件，不计作已完成。",
        ),
    ];
    json!({
        "skill":plan.map(|p| skills::id(p.current())),
        "allowed_actions":allowed,
        "actions":actions,
    })
}
