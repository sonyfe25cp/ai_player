---
name: careful-turn-in
description: 仅在玩家明确点名任务并已打开交付面板时继续。遇到标题不符、可选奖励或回执不明时交还玩家。
target: turn-in-quest
---
# 只交当前面板里的指定任务

## 触发条件

玩家原话必须给出完整任务名。只处理已经打开的任务面板。若缺少名称、面板未打开或有多个同名候选，用 stop 告诉玩家需要确认哪一项。不要自行走动、寻找 NPC 或切换面板。

## 操作

先核对玩家指定的标题、画面标题和 observation.dialog。任何一项缺失或冲突都用 stop。若 observation.reward_choice 为真或画面要求选择奖励，立即 stop。

每轮只提议 allowed_actions 允许的一步。只用 dialog，title 照录完整标题，button 选择当前页明确可见的 quest、continue 或 complete。跳过不存在的页面。禁止 accept、point 和重复点击。若已点完成，只等本机核实。

## 验证

只有新帧 observation.quest_completed 与本次标题相符且本机核实成功，才能结束交付。面板消失、计数已满、按钮已点击都不足以证明交付。

## 恢复

前一页正在切换时可短暂 wait。若面板持续不变、收到错误提示或回执无法确认，用 stop 说明原因。不要改交其他任务。
