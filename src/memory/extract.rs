//! Conservative, local interpretation of a player's own words. The caller
//! resolves an empty topic label against the active conversation, if any.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Change {
    Preference { slot: &'static str, value: String },
    ForgetPreference(&'static str),
    Goal(String),
    FinishGoal(String),
    CancelGoal(String),
    Progress(String),
    Topic { label: String, deferred: bool },
    CloseTopic(String),
}

use Change::*;

fn has(s: &str, words: &str) -> bool {
    words.split_whitespace().any(|word| s.contains(word))
}

fn after<'a>(s: &'a str, words: &str) -> Option<&'a str> {
    words
        .split_whitespace()
        .find_map(|word| s.strip_prefix(word))
        .map(str::trim)
}

fn before<'a>(s: &'a str, words: &str) -> Option<&'a str> {
    words
        .split_whitespace()
        .find_map(|word| s.strip_suffix(word))
        .map(str::trim)
}

fn is_question(s: &str) -> bool {
    if s.ends_with(['?', '？', '吗', '呢', '嘛']) {
        return true;
    }
    // “别总问我下一步做什么” is a request, even though it quotes a question.
    if after(s, "别总 别再 不要再 不用再 以后别").is_some() {
        return false;
    }
    s.ends_with('么')
        || has(
            s,
            "怎么 哪里 哪个 哪些 哪儿 哪种 什么 为啥 为何 要不要 可不可以 是不是 能不能 有没有 该不该 是否 几级 多少 或者去",
        )
        || (s.contains("还是") && !s.starts_with("我还是"))
}

const REMINDERS: [(&str, &str); 4] = [
    ("职业提醒", "职业 角色"),
    ("等级提醒", "等级 几级 多少级"),
    ("地点提醒", "地图 位置 地点 地名"),
    ("战斗建议", "杀怪 打怪 选怪 拉怪 单拉 战斗建议"),
];

fn preference_slot(s: &str) -> &'static str {
    if has(
        s,
        "单人 单刷 独狼 单练 一个人 组队 和朋友 独自 单打 单玩 单排 独行 自己玩 双人",
    ) {
        "组队偏好"
    } else if has(
        s,
        "说话 语气 提醒 解说 建议 聊天 话多 话少 安静 啰嗦 简短 简洁 播报",
    ) {
        "交流偏好"
    } else {
        "兴趣"
    }
}

fn preferences(s: &str, out: &mut Vec<Change>) -> bool {
    if has(
        s,
        "别总问我下一步 别再问我下一步 别总问我接下来 不用一直问我 每次都问我 少问我下一步",
    ) {
        out.push(Preference {
            slot: "提醒频率",
            value: "别总问我下一步".into(),
        });
        return true;
    }
    if has(
        s,
        "话少点 少说两句 少说一点 说简短点 说短一点 说话简短 简短一点 说话少一点 话少一点 别太啰嗦 别啰嗦 可以多说点 多聊一点",
    ) {
        out.push(Preference {
            slot: "交流偏好",
            value: s.to_owned(),
        });
        return true;
    }
    let forget = has(
        s,
        "忘掉 忘记 清除 删掉 取消偏好 不再偏好 不用记 别记 记错了 不算了",
    ) || (s.contains("偏好") && has(s, "取消 删除 清空 撤销"));
    let restore = has(
        s,
        "可以再提醒 可以提醒 恢复提醒 可以再说 可以再提 重新提醒 可以再聊",
    );
    let suppress = has(
        s,
        "不要再 别再 别总 不要总 别老 不要老 不用再 不想听 别反复 不要反复 别一直 不要一直 少说点 少提 别重复 别提醒 别报 不用提醒",
    );
    if forget || restore || suppress {
        let initial = out.len();
        for (slot, terms) in REMINDERS {
            if has(s, terms) && !has(s, "组队偏好 探索地图") {
                out.push(if restore || forget {
                    ForgetPreference(slot)
                } else {
                    Preference {
                        slot,
                        value: "不主动提".into(),
                    }
                });
            }
        }
        if out.len() != initial {
            return true;
        }
        if forget && has(s, "偏好 喜欢 兴趣 习惯 单刷 组队 单练") {
            out.push(ForgetPreference(preference_slot(s)));
            return true;
        }
        if restore || (suppress && has(s, "提醒 重复 啰嗦 说了 提了 解说 说同样")) {
            out.push(if restore {
                ForgetPreference("提醒频率")
            } else {
                Preference {
                    slot: "提醒频率",
                    value: "减少主动提醒，避免重复".into(),
                }
            });
            return true;
        }
    }
    let explicit = after(
        s,
        "我现在更喜欢 我现在喜欢 我现在不喜欢 我更偏爱 我更喜欢 我比较喜欢 我不太喜欢 我不喜欢 我最喜欢 我只喜欢 我喜欢 我更倾向于 我更偏好 我偏好 我习惯 我讨厌 我偏爱 我不爱 我爱 我一般喜欢 我通常喜欢 我不再喜欢 我的偏好是 我更爱 我比较偏爱 现在我更喜欢 以后我更喜欢 我还是喜欢 我平时喜欢 我平时爱 我还喜欢 我也喜欢 我最近喜欢 我挺喜欢",
    );
    let habit = after(s, "我一般 我通常 我平时 我一直 我习惯 我向来 我还是 我更想 我改成 我改为 以后改成 以后改为 我现在改成").is_some()
        && preference_slot(s) == "组队偏好";
    let disinterest = s.starts_with("我对") && has(s, "不感兴趣 没兴趣 不感冒");
    if explicit.is_some_and(|rest| {
        !matches!(
            rest,
            "" | "这个" | "那个" | "这个啊" | "啊" | "呀" | "呢" | "的" | "了" | "它" | "这样"
        )
    }) || habit
        || disinterest
    {
        out.push(Preference {
            slot: preference_slot(s),
            value: s.to_owned(),
        });
        return true;
    }
    false
}

// These are conversational controls, not permission to start a microphone
// or share a transcript. Only an explicit player statement changes them.
fn chat_control(s: &str) -> Option<Change> {
    if let Some(rest) = after(s, "别主动聊 不要主动聊 不用主动聊 别再主动聊 不要再主动聊")
        && !rest.starts_with('天')
        && rest.trim_end_matches(['吧', '了', '啊']).chars().count() >= 2
    {
        return Some(if has(rest, "游戏外 游戏以外 生活 题外话") {
            Preference {
                slot: "聊天范围",
                value: "只聊游戏".into(),
            }
        } else {
            CloseTopic(topic_label(rest))
        });
    }
    let stop = has(
        s,
        "别主动 不要主动 不用主动 别再主动 不要再主动 不可以主动 不许主动",
    ) && has(
        s,
        "主动聊 主动说话 主动开口 主动闲聊 主动找我聊 主动跟我聊 主动和我聊 主动搭话",
    );
    let (slot, value) = if stop
        || has(
            s,
            "先别聊天 先别说话 我想安静 让我安静 我想静静 别打扰我 不要打扰我 暂停主动聊天 关闭主动聊天 不想闲聊 我问你再说 我问你再答",
        ) {
        ("主动聊天", "暂停主动闲聊")
    } else if has(
        s,
        "可以主动说话 可以主动聊 恢复主动聊天 开启主动聊天 继续主动聊 可以主动找我聊 可以主动跟我聊 可以找我聊天 可以说话了 可以聊天了",
    ) && !has(s, "不可以 不能")
    {
        ("主动聊天", "允许主动闲聊")
    } else if has(
        s,
        "不要只聊游戏 别只聊游戏 不用只聊游戏 可以聊点游戏外 可以聊点游戏以外 可以聊游戏以外 可以聊游戏外 也可以聊游戏外 可以聊点生活 可以聊生活 游戏以外也可以聊 游戏外的也能聊 不限游戏 不限于游戏",
    ) && !has(s, "不可以 不能")
    {
        ("聊天范围", "可以聊游戏以外的事")
    } else if has(
        s,
        "只聊游戏 只想聊游戏 只说游戏 只谈游戏 只聊和游戏 只聊跟游戏 别聊游戏外 别再聊游戏外 不要聊游戏外 不聊游戏外 不聊游戏以外 不想聊游戏外 不想聊游戏以外 不可以聊游戏外 不要聊生活 别聊生活 别聊题外话 不聊题外话",
    ) && !has(s, "只聊游戏外 只聊游戏以外 只想聊游戏外")
    {
        ("聊天范围", "只聊游戏")
    } else if !has(s, "下一步 接下来")
        && has(
            s,
            "别反问 别问我 不要问我 不用问我 别总问 不要总问 别老问 别追问 别再问 不要反问 不要追问 别总是问 别老是问 别再反问 少问点 不用反问 别总反问 不要总反问 别以反问 不要以反问 别总用反问 不要总用反问 别总是反问 不要每次都反问 别每次都反问 别总以反问 不要总以反问",
        )
    {
        ("闲聊追问", "避免追问")
    } else if has(
        s,
        "可以问我了 现在可以问我 可以追问了 可以适当追问 以后可以问我 可以向我提问 恢复追问",
    ) && !has(s, "不可以 不要 不能")
    {
        ("闲聊追问", "可以适当追问")
    } else {
        return None;
    };
    Some(Preference {
        slot,
        value: value.into(),
    })
}

fn topic_label(s: &str) -> String {
    let s = s.trim().trim_end_matches(['了', '吧', '啊', '呀', '啦']);
    let s = before(s, "这个话题 的事 这件事 这块 这一块 方面").unwrap_or(s);
    if matches!(
        s,
        "这个" | "这个话题" | "这件事" | "这些" | "那个" | "它" | "这事" | "了" | "这部分"
    ) {
        String::new()
    } else {
        s.trim_matches(['《', '》', '「', '」']).to_owned()
    }
}

fn topic(s: &str) -> Option<Change> {
    let s = s.trim_end_matches(['吧', '啊', '呀', '啦']);
    let s = after(s, "今天 现在 这会儿 这次 我们 咱们").unwrap_or(s);
    if matches!(
        s,
        "我不喜欢这个话题" | "我对这个话题没兴趣" | "这个话题没兴趣"
    ) {
        return Some(CloseTopic(String::new()));
    }
    let later = "以后再聊 回头再聊 下次再聊 下回再聊 等会儿再聊 等会再聊 待会儿再聊 待会再聊 稍后再聊 晚点再聊 改天再聊 过会再聊 以后再说 回头再说 下次再说 晚点再说 改天再说 先不聊了 先不聊 暂时不聊了 暂时不聊 先不说 暂时不谈 先放一放 之后再谈 晚点再谈";
    let close = "别再聊 不再聊 不用再聊 不要再聊 我不想聊 不想聊 别聊 不要聊 不聊了 聊完了 说完了 到此为止 聊到这 聊到这里 就到这里";
    let later_intent = "我以后想聊 我下次想聊 我回头想聊 以后想聊 下次想聊 有空再聊 之后再聊 下次我们聊 以后我们聊 改天聊 回头聊 下次聊 晚点聊 以后聊";
    let now = "我想聊聊 我想聊 我想听听 我想听 继续聊聊 继续聊 先聊聊 先聊 聊一聊 聊聊 讲讲 说说 能讲讲 讲一下 说一下 聊下 聊";
    let (label, deferred, closed) = if let Some(rest) = after(s, later)
        .or_else(|| before(s, later))
        .or_else(|| after(s, later_intent))
    {
        (rest, true, false)
    } else if let Some(rest) = after(s, close).or_else(|| before(s, close)) {
        (rest, false, true)
    } else if let Some(rest) = after(s, now) {
        (rest, false, false)
    } else {
        return None;
    };
    let label = topic_label(label.trim_start_matches('聊'));
    if label.chars().count() > 30 || (label.is_empty() && !deferred && !closed) {
        return None;
    }
    Some(if closed {
        CloseTopic(label)
    } else {
        Topic { label, deferred }
    })
}

fn objective(s: &str) -> Option<Change> {
    if after(s, "他 她 你 队友 朋友 别人 假设 比如 不是 我没说").is_some()
        || has(
            s,
            "还不确定 不知道 不一定 打算不 准备好 并没有 没打算 不要取消 别取消 别放弃 还没想好 还没决定 暂时没想好 不想放弃",
        )
    {
        return None;
    }
    if has(
        s,
        "取消计划 计划取消 取消目标 放弃目标 目标取消 放弃计划 不做这个任务了 不做了 我不去了 我改主意了 不打算去了 不打算做了",
    ) || (after(s, "我不去 我不想去 我不打算去 我不做 我不想做 我不准备去").is_some()
        && s.ends_with('了'))
    {
        return Some(CancelGoal(s.to_owned()));
    }
    if has(
        s,
        "还差 还剩 只剩 差一点 还没 已经打了 已经杀了 已经收集 已经攒了 已经攒到 已经练到 已经刷了 刚打了 我正在 我在做 我刚到 我已经到 我已经升 我刚升 我升到 做了一半 完成了一半 做完一半 做到第 进行到 进度是 进度到 我在刷 我在练 我在攒 我刚打到 我刚做到 我刚收集 我已经拿到 我最近在 我这几天在 我这周在 我目前在",
    ) && !has(s, "我想 我打算 我准备")
    {
        return Some(Progress(s.to_owned()));
    }
    let intention = after(s, "我今天的目标是 我的长期目标是 我的长期目标 我的目标是 我的计划是 长期目标是 目标是 我决定 我改成去 我改为去 我先去 我得去 先去 先把 下一步去 接下来去")
        .or_else(|| after(s, "我想 我要").and_then(|text| after(text, "先 去 把 练 做 刷 升 打 接 学 换 冲 回 攒 钓 挖 采 逛 跑 玩 买 找 下 清 拿 解锁 完成 试试 体验 收集 探索 挑战 通关")));
    let when = "这周 这几天 最近 这次 今天 今晚 明天 下周 这个月 以后 将来 长期 接下来 下一步 现在";
    let timed = after(s.strip_prefix('我').unwrap_or(s), when);
    let plan = intention.or_else(|| match timed {
        Some(text) => after(
            text.strip_prefix('我').unwrap_or(text),
            "想 要 准备 打算 计划",
        ),
        None => after(s, "我打算 我准备 我计划 打算去 准备去"),
    });
    if plan.is_some_and(|rest| {
        !rest.is_empty() && !has(rest, "好了 好啦 看看能不能 知道 问问 问一下 的是")
    }) {
        return Some(Goal(s.to_owned()));
    }
    if matches!(
        s,
        "完成了" | "做完了" | "搞定了" | "交完了" | "打完了" | "达成了" | "做完啦"
    ) || has(
        s,
        "计划完成 目标完成 目标达成 目标已经达成 任务完成了 任务做完了 任务交了 我已经做完 我已经完成 我完成了 我做完了 我打完了 我已经交了 我刚交了 我搞定了 我攒够了",
    ) {
        return Some(FinishGoal(s.to_owned()));
    }
    None
}

pub(super) fn extract(question: &str) -> Vec<Change> {
    let mut out = Vec::new();
    // Quoted speech can include multiple stops. Do not split it into apparent
    // first-person statements. Game titles in book brackets remain usable.
    if question.contains(['“', '”', '"', '‘', '’', '「', '」'])
        || has(
            &question.to_ascii_lowercase(),
            "密码 账号 住址 身份证 手机号 验证码 密钥 token apikey api_key api-key",
        )
    {
        return out;
    }
    for sentence in question.split_inclusive(['。', '！', '!', '？', '?', '；', ';', '\n']) {
        if has(
            sentence,
            "如果 假如 假设 要是 万一 除非 的话 也许 可能 说不定 大概 打个比方 他说 她说 他们说 你说我 你说过 别人说 队友说 朋友说 听说 任务写 任务说 屏幕 画面里 聊天里 显示的 系统提示 转述 举例 例如 你觉得我 猜我",
        ) {
            continue;
        }
        for part in sentence.split(['，', ',']) {
            let part = part.trim().trim_end_matches(['。', '！', '!', '；', ';']);
            let s = after(
                part,
                "请记住 记住 请记一下 帮我记住 你记一下 其实 不过 但是",
            )
            .unwrap_or(part)
            .trim_start_matches(['：', ':'])
            .trim();
            if s.is_empty() || s.contains(['：', ':']) || s.chars().count() > 64 {
                continue;
            }
            if !is_question(s) {
                if let Some(control) = chat_control(s) {
                    out.push(control);
                    continue;
                }
                if let Some(change) = topic(s) {
                    out.push(change);
                    continue;
                }
                if preferences(s, &mut out) {
                    continue;
                }
                if let Some(change) = objective(s) {
                    out.push(change);
                    continue;
                }
            }
            // Questions can start a discussion but never author a player fact.
            if let Some(label) = "天赋 装备 专业技能 副本 剧情 坐骑 钓鱼 烹饪 采矿 采药 炼金 锻造 附魔 宠物 声望 任务路线 技能搭配"
                .split_whitespace().find(|word| s.contains(word)) {
                let change = Topic { label: label.into(), deferred: false };
                if !out.contains(&change) {
                    out.push(change);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pref(slot: &'static str, value: &str) -> Change {
        Preference {
            slot,
            value: value.into(),
        }
    }

    #[test]
    fn compound_turn_keeps_the_player_words_without_the_question() {
        assert_eq!(
            extract("我喜欢单人练级，我想去赤脊山，怎么走？"),
            [
                pref("组队偏好", "我喜欢单人练级"),
                Goal("我想去赤脊山".into())
            ]
        );
        assert_eq!(
            extract("我改主意了。我改成去湖畔镇！"),
            [
                CancelGoal("我改主意了".into()),
                Goal("我改成去湖畔镇".into())
            ]
        );
        assert_eq!(
            extract("我喜欢剧情、钓鱼和探索。"),
            [pref("兴趣", "我喜欢剧情、钓鱼和探索")]
        );
    }

    #[test]
    fn no_goals_from_reports_guesses_or_questions() {
        for q in [
            "任务写着我准备去副本",
            "他说，“我喜欢组队”",
            "你觉得我想去赤脊山吗？",
            "要是明天有空，我想去挖矿",
            "我可能想去赤脊山",
            "我打算去哪里？",
            "假如我喜欢单刷，我打算去哪里？",
            "什么职业",
            "我喜欢用匕首吗？",
            "我准备好了",
            "队友还差三只",
            "我想知道怎么走",
        ] {
            assert!(extract(q).is_empty(), "{q}");
        }
    }

    #[test]
    fn preferences_have_stable_slots_and_can_be_retracted() {
        assert_eq!(
            extract("我不喜欢组队，我现在更喜欢单刷"),
            [
                pref("组队偏好", "我不喜欢组队"),
                pref("组队偏好", "我现在更喜欢单刷")
            ]
        );
        assert_eq!(extract("忘掉我的组队偏好"), [ForgetPreference("组队偏好")]);
        assert_eq!(
            extract("别总说等级、职业和打怪建议了。"),
            [
                pref("职业提醒", "不主动提"),
                pref("等级提醒", "不主动提"),
                pref("战斗建议", "不主动提")
            ]
        );
        assert_eq!(
            extract("以后可以提醒我等级了"),
            [ForgetPreference("等级提醒")]
        );
        for s in ["话少点", "说简短点"] {
            assert_eq!(extract(s), [pref("交流偏好", s)]);
        }
        assert_eq!(
            extract("别总问我下一步"),
            [pref("提醒频率", "别总问我下一步")]
        );
    }

    #[test]
    fn ambiguous_or_sensitive_text_does_not_override_an_active_goal() {
        for s in [
            "我还没想好",
            "别取消计划",
            "我想去赤脊山还是湖畔镇",
            "我的目标是找回账号密码",
        ] {
            assert!(extract(s).is_empty(), "{s}");
        }
        assert_eq!(extract("我计划完成悬赏"), [Goal("我计划完成悬赏".into())]);
        assert_eq!(
            extract("我已经攒了90金"),
            [Progress("我已经攒了90金".into())]
        );
        assert_eq!(
            extract("别总问我下一步做什么"),
            [pref("提醒频率", "别总问我下一步")]
        );
    }

    #[test]
    fn distinguish_plans_progress_and_outcomes() {
        for s in [
            "我这周想冲到40级",
            "我的长期目标是攒钱买马",
            "我的长期目标拿到坐骑",
            "我想攒100金",
            "我想冲满级",
            "我想下副本",
            "我想钓鱼",
            "以后想学钓鱼",
            "今天我想去西部荒野",
            "我打算回城",
            "我准备去闪金镇",
        ] {
            assert_eq!(extract(s), [Goal(s.into())], "{s}");
        }
        for s in [
            "我最近在练钓鱼",
            "我还差两只",
            "我已经打了7只",
            "我还没做完",
            "我已经完成了一半",
        ] {
            assert_eq!(extract(s), [Progress(s.into())], "{s}");
        }
        assert_eq!(extract("我已经做完了"), [FinishGoal("我已经做完了".into())]);
        assert_eq!(
            extract("我不想去赤脊山了"),
            [CancelGoal("我不想去赤脊山了".into())]
        );
    }

    #[test]
    fn delayed_and_active_topics_stay_distinct() {
        for s in [
            "先不聊钓鱼",
            "回头再聊钓鱼吧",
            "钓鱼以后再聊",
            "以后想聊聊钓鱼",
        ] {
            assert_eq!(
                extract(s),
                [Topic {
                    label: "钓鱼".into(),
                    deferred: true
                }],
                "{s}"
            );
        }
        for s in ["先不聊这个", "回头再说"] {
            assert_eq!(
                extract(s),
                [Topic {
                    label: String::new(),
                    deferred: true
                }]
            );
        }
        assert_eq!(extract("别再聊宠物了"), [CloseTopic("宠物".into())]);
        assert_eq!(extract("这个话题聊完了"), [CloseTopic(String::new())]);
        assert_eq!(
            extract("聊聊死亡矿井的故事"),
            [Topic {
                label: "死亡矿井的故事".into(),
                deferred: false
            }]
        );
        assert_eq!(
            extract("这个天赋怎么样？"),
            [Topic {
                label: "天赋".into(),
                deferred: false
            }]
        );
    }
}
