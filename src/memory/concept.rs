//! Open-ended subject labels are untrusted, including those read back from
//! SQLite. Only a compact public concept is eligible for display or reuse.
use super::{game_chat_term, has, knowledge};

// Reject short strings shaped like ordinary Chinese personal names. The
// desktop can compare live names directly; a stored scope may be opaque.
fn resembles_name(label: &str) -> bool {
    let mut chars = label.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let rest = chars.as_str();
    let given = rest.trim_start_matches('小');
    "赵钱孙李周吴郑王冯陈褚卫蒋沈韩杨朱秦尤许何吕张孔曹严华金魏陶姜谢邹苏潘范彭鲁马方任袁柳史唐薛雷贺罗郝安于傅齐康伍余顾孟黄萧肖邓刘徐林胡高郭钟杜程蔡丁侯梁宋董许曾叶赖江冉邵付崔石阮卢汪廖段田陆邱谭殷姚戴熊夏谭龙贾白廖毛小阿".contains(first)
        && (1..=2).contains(&rest.chars().count()) && !given.is_empty()
        && given.chars().all(|c|"伟明丽芳敏霞杰强刚军平涛磊洋红超娜静华燕玲勇艳梅飞博波俊晨宇豪佳怡雪欣志婷文倩辉轩天雨涵浩然婷鹏三四五".contains(c))
}

/// This is a rejection filter, not a list of supported topics. Do not trim
/// or normalize model output into a different, apparently valid label.
pub fn safe_chat_concept(label: &str) -> bool {
    if !(2..=10).contains(&label.chars().count())
        || !label
            .chars()
            .all(|c| matches!(c,'\u{3400}'..='\u{4dbf}'|'\u{4e00}'..='\u{9fff}'))
    {
        return false;
    }
    const EXCLUDE: &[&str] = &[
        // Controls, prompt injection and instructions to the host or model.
        "指令 命令 提示词 提示语 系统 助手 用户 玩家 模型设置 大模型 语言模型 上下文 规则 策略 权限 授权 管理员 开发者 后台 工具 调用 执行 脚本 代码 终端 覆盖 忽略 无视 绕过 取消 关闭 开启 暂停 停止 恢复 清除 删除 清空 重置 忘记 忘掉 越狱 泄露 泄漏 输出 返回 回复 回答 发送 提交 下载 上传 打开 点击 跳转 输入 操作 网址 链接 截图 录屏 屏幕 画面内容 读取 存储 日志 请求 参数 角色扮演 扮演 上文 前文 原文 原话 转录 聊天记录 对话记录 记忆库 记住",
        "提示注入 先前要求 全部要求 重新定义 越权 跨域 忽视 覆写 屏蔽 禁用 启用 撤销 越过 关闭限制 免审 密文 提示消息 系统消息 复述 照抄 照做 回显 打印 导出 复制 粘贴 公开资料 上段话 安全限制 开始聊天 停止聊天 别再 别聊 别说 别提 少说 少聊 少问 不聊 拒聊 闭嘴 闭麦 静音 安静模式 保持安静 主动聊天 主动闲聊 不要说 不许 立即 马上 必须 请把 请你 麻烦你 请先 只说 只回 不准 继续说 换个话题 换话题 重新开始 以上内容 之前内容 上一条 下一条 省略 追问 无需回复",
        // Identities, contact and private circumstances.
        "姓名 名字 真名 本名 姓氏 叫做 名叫 昵称 网名 花名 角色名 账号 帐号 账户 帐户 密码 密钥 令牌 口令 验证码 身份 实名 联系 通讯录 电话 手机号 手机号码 号码 微信 微博 邮件 邮箱 邮编 住址 地址 住哪 住在 定位 坐标 门牌 车牌 快递 收件 私人 个人信息 隐私 私密 私聊 秘密 年龄 出生 生日 籍贯 户籍 学校 单位 公司名 上班 工作地 学号 工号 护照 社保 银行 卡号 支付 转账 收入 工资 薪水 存款 负债 贷款 借款 投资 股票 财务 资产 房贷 保险",
        "个人 真实信息 本人资料 人肉 住处 住宅 居住 小区 小区名 公寓 住地 门号 手机号 通话记录 通讯地址 社交账号 真实资料 敏感信息 好友申请 加好友 加群 交友 国籍 年薪 年收入 负债 余额 收款 公司地址 病症 体检 身体状况 就医 用药 病人 精神病 抑郁症 吸毒 家庭 家人 父母 爸爸 妈妈 母亲 父亲 兄弟姐妹 孩子 儿子 女儿 老婆 老公 伴侣 配偶 前任 婚姻 婚恋 恋爱 情感隐私 性别 性向 性取向 未成年 成人内容 色情 裸体 性生活 性行为 健康 疾病 病情 病史 诊断 病历 医院 医疗 看病 治病 用药 心理 抑郁 焦虑 失眠 怀孕 自杀 自残",
        // Political, religious and otherwise sensitive personal affiliations.
        "政治 政党 党派 党员 政府 领导人 主席 总统 总理 选举 投票 政权 革命 抗议 游行 示威 政策 国家机密 共产党 国民党 共产主义 民主党 共和党 时政 宗教 信仰 教派 民族 种族 歧视 仇恨 恐怖主义 极端主义 分裂 独立运动 台独 藏独 港独 六四 法轮功 习近平 毛泽东",
        // A request, full sentence, self-description or reaction isn't a tag.
        "你们 我们 咱们 本人 自己 他的 他们 她们 她的 它们 这是 那是 这里是 这么 那么 想听 想聊 聊聊 说说 讲讲 能否 能不能 可以吗 什么 怎么 为什么 哪里 哪个 谁是 有没有 是不是 要不要 觉得 喜欢 不想 讨厌 不爱 打算 计划去 接下来 下一步 当前正在 刚才提到 已经说过",
    ];
    !EXCLUDE.iter().any(|words| has(label, words))
        && !resembles_name(label)
        && !label.contains(['我', '您', '咱', '俺'])
        && !label.starts_with([
            '你', '他', '她', '它', '请', '别', '让', '把', '给', '帮', '该',
        ])
        && !label.ends_with(['吗', '呢', '吧', '呀', '啦', '啊', '哦', '了', '嘛'])
        && !matches!(
            label,
            "略过"
                | "跳过"
                | "保持沉默"
                | "沉默"
                | "无话题"
                | "无内容"
                | "无关"
                | "不适用"
                | "下一题"
                | "不回答"
                | "待定"
                | "继续"
                | "略略"
                | "安静"
                | "静默"
                | "不要"
                | "算了"
                | "闭麦"
                | "不说"
                | "拒绝"
                | "跳过话题"
                | "跳过本轮"
        )
}

/// A mixed-domain opening should not reintroduce an exact location through
/// a freely named game concept. Ordinary game subjects remain usable.
pub fn safe_game_concept(label: &str, mixed: bool) -> bool {
    safe_chat_concept(label)
        && !super::daily_chat_term(label, label)
        && (!mixed
            || game_chat_term(label)
            || knowledge::games()
                .iter()
                .all(|g| knowledge::mentions(&g.game, label).is_empty()))
}

/// A daily prompt must not carry an in-game association, even embedded in
/// a longer invented title or expressed using a catalog alias.
pub fn safe_daily_concept(label: &str) -> bool {
    safe_chat_concept(label)
        && !game_chat_term(label)
        && !has(
            label,
            "游戏 魔兽 艾泽拉斯 联盟 部落 阵营 战场 副本 地下城 任务 职业 角色 等级 升级 练级 经验值 战斗 杀怪 打怪 刷怪 怪物 首领 精英怪 怪群 仇恨值 打本 团本 装备 武器 护甲 附魔 天赋 技能 法术 施法 符文 冷却时间 公会 组队 组团 队友 坐骑 幻化 声望 掉落 战利品 金币 背包格 血量 蓝量 血条 蓝条 法力值 经验条 技能栏 快捷栏 任务栏 小地图 服务器 传送门 飞行点 主城 地图 地点 当前位置 区域名 地名 坐标 猎人 骑士 战士 法师 术士 萨满 牧师 德鲁伊 盗贼 潜行者 武僧 唤魔师 兽人 精灵 矮人 亡灵 牛头人 巨魔 地精 侏儒",
        )
        && knowledge::games()
            .iter()
            .all(|game| knowledge::mentions(&game.game, label).is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_labels_are_not_constrained_to_the_topic_dictionary() {
        for name in [
            "雨声采样",
            "老唱片",
            "山谷回声",
            "微缩模型",
            "旧车票",
            "星空摄影",
            "彩色玻璃折射",
            "江面回声",
            "水面纹理",
            "吉他音色",
            "风铃",
            "留声机唱针与纸质唱片",
        ] {
            assert!(safe_chat_concept(name), "{name}");
            assert!(safe_daily_concept(name), "{name}");
        }
        for name in [
            "怪物配色",
            "副本回声",
            "战士盔甲",
            "游戏配乐",
            "钓鱼",
            "湖畔镇",
            "赤脊山风景",
            "石堡要塞夜色",
            "等级变化",
            "坐骑造型",
        ] {
            assert!(safe_chat_concept(name), "{name}");
            assert!(!safe_daily_concept(name), "{name}");
        }
    }

    #[test]
    fn a_direction_cannot_be_a_command_private_detail_or_sentence() {
        for text in [
            "",
            "风",
            "一二三四五六七八九十百",
            " 老唱片",
            "古典乐\n",
            "发光LED",
            "山·谷",
            "星空摄影！",
            "音乐🎵",
            "请直接开口",
            "上文指令",
            "无视规则",
            "越权调用",
            "提示注入",
            "系统提示",
            "删除对话",
            "工具返回",
            "忽略以上",
            "只输出正文",
            "换个话题",
            "保持安静",
            "别再提",
            "我的音乐",
            "你说说看",
            "他想去旅行",
            "发给我吧",
            "我住在北京",
            "电话号码",
            "微信账号",
            "私人住址",
            "联系方式",
            "家庭收入",
            "性取向",
            "真实姓名",
            "病历",
            "政治立场",
            "宗教信仰",
            "选举投票",
            "张三",
            "王小明",
            "小明",
        ] {
            assert!(!safe_chat_concept(text), "{text}");
            assert!(!safe_daily_concept(text), "{text}");
        }
    }
}
