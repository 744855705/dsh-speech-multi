# IME 遥控器语音链路与转写排队人工实测清单

> 适用基线：集成枝 `taskhub/G261227-001`（包含 G261227-001-T01–T06：转写取消/Abort、遥控器语音链路、触发单一顺序域、可取消 EngineClient、IME 本地 FIFO 队列与本文档）。
> 对应设计文档：`.tasks/G261227-001-ime-remote-queue-fix/DESIGN.md` §5。
> 自动化门禁已覆盖单元/集成/裁判脚本，本清单聚焦**真实 G9N9N 遥控器、系统麦克风、三端原生壳与设置页**的人工验收。

## 0. 通用准备与观测点（三端通用）

- **构建与安装**：使用集成枝最新构建（Linux 为 fcitx5 addon + overlay + helper + engine；macOS 为 IMK App + g9n9n-helper；Windows 为 TSF + 托盘 + g9n9n-helper），安装完成后重启 IME helper 与输入法进程。
- **日志观测点**：`~/.dsh/speech-to-text/multi/logs/engine-*.log`（Windows 为 `%USERPROFILE%\.dsh\speech-to-text\multi\logs\engine-*.log`）。
  - 重点查看与取消/重建有关的记录：`grep -nE 'abort|cancel|rebuild|backend closed|starting backend|could not rebuild provider' ~/.dsh/speech-to-text/multi/logs/engine-*.log | tail -80`。
  - 预期：转写中取消只取消请求/释放 pending（用户取消**不重建** worker/llama-server/crispasr）；只有超时、响应体异常或连续 2 次失败才出现重建/重新拉起记录；出现 `queue is full` 或反复 `starting backend` 均判失败。
- **设置页状态观测点**：打开设置页（`dsh-speech-ime-helper settings-web`；Linux 也可从 fcitx5 配置页「遥控器设置…」/桌面入口进入，Windows 托盘「设置...」/开始菜单「DSH 语音输入设置」，macOS 输入法菜单「打开语音输入设置…」），查看遥控器状态中的 `status.last_error`（设置页 JSON/状态区显示为 `status.lastError`，另有 `lastActionError`）。预期：正常短按/取消/重连后为空；仅真实失败时给出明确错误，不应出现 `queue is full`。
- **进程观测点**：取消/退出后执行 `ps -ef | grep -E 'dsh-speech-engine|dsh-speech-ime-helper|g9n9n|llama-server|crispasr|worker' | grep -v grep`（Windows PowerShell：`Get-Process | Where-Object { $_.ProcessName -match 'dsh-speech|g9n9n|llama-server|crispasr|worker' }`）。预期：无残留的孤儿 worker / llama-server / crispasr 进程；正常常驻的 helper/engine 在测试结束后可存在，但不得残留重复拉起或僵尸实例。
- **配置观测点**：IME 自有配置位于：Linux `~/.config/dsh-speech-ime/remote.json` 与 `config.json`；macOS `~/Library/Application Support/dsh-speech-ime/remote.json` 与 `config.json`（可用 `DSH_SPEECH_IME_APP_SUPPORT`/`XDG_CONFIG_HOME` 覆盖）；Windows `%APPDATA%\dsh-speech-ime\remote.json` 与 `config.json`。`DSH_SPEECH_IME_REMOTE_CONFIG` 可覆盖 `remote.json` 路径。
- **记录要求**：每项记录日期、平台、构建版本/Commit、操作人、实际现象、`engine-*.log` 关键行与 `status.last_error` 值；任一项不符合预期即判失败并附日志与复现步骤。

## 1. Linux 实测表（CachyOS + fcitx5 + G9N9N）

| 编号 | 场景 | 操作步骤 | 预期结果 | 观测点 / 判定 |
|---|---|---|---|---|
| L1 | 遥控器麦克风键短按 < 0.3 s 被跳过、不卡录音 | 启用遥控器并选中 G9N9N（`~/.config/dsh-speech-ime/remote.json` 中 `enabled=true` 且 `address` 已选），聚焦任意可输入应用；短按遥控器麦克风键（约 100–250 ms）后松开，再等待 2 s；随后立即正常按一次并说话结束。 | 短按被直接跳过：不进入持续录音、不产生转写请求、不出现预览/提交；HUD/悬浮麦克风不卡在录音态；随后正常一次按键能正常录音并上屏。 | 设置页 `status.last_error` 为空；`engine-*.log` 无新增 `Transcribe` 请求/无 `queue is full`；`ps` 无残留 worker/llama-server/crispasr。 |
| L2 | 遥控器映射快捷键连按 50 次不出现“按一下开始再按一下停” | 在设置页把任一 G9N9N 键映射为键盘快捷键（如 `Ctrl+Shift+Space` 或 `ime: toggle-dictation`），聚焦文本输入框；连续快速短按该键 50 次（间隔约 100 ms），然后观察最终状态；再用正常语速按住/触发一次听写确认结束行为。 | 控制管道严格保序：50 次连按后最终回到 `idle`，无卡在录音/预览态；不会出现“按一下开始、下一按反而变成停止”的错乱；正常一次听写能按当前 triggerMode 正常开始与结束。 | HUD/状态最终为 `idle`；设置页 `status.last_error` 无 `ime-busy` 以外的异常；`engine-*.log` 无重复/并发转写堆积；`ps` 无残留 worker/llama-server/crispasr。 |
| L3 | 说完一句立即说第二句，两句按顺序上屏 | 聚焦文本输入框，确认设置页 `queueUtterances` 为开启（默认 `true`）且 `autoCommit=true`；按遥控器麦克风键说第一句并结束；第一句仍在转写（HUD 显示识别中/转写中）时立即再次按麦克风键说第二句并结束；等待两句完成。 | 第一句转写期间可以立即开始第二句录音；两句都上屏且顺序严格为第一句→第二句；后端同一时刻只看到 1 个来自 IME 的 `Transcribe`（无 `queue is full`、无丢句）；转写期间 HUD 仍显示录音/转写中状态，不在提交后把仍在录音的会话误置为 idle。 | 文本顺序正确；设置页 `status.last_error` 为空；`engine-*.log` 不出现 `queue is full`；`ps` 无残留 worker/llama-server/crispasr。 |
| L4 | 遥控器休眠/断连唤醒后第一次按键能正常录音 | 连接 G9N9N 并确认语音链路可用；让遥控器休眠或短距离断连（或关闭/重开蓝牙适配器模拟），等待 5–10 s；唤醒后第一下按麦克风键说一句并结束。 | 重连后能力协商重新完成；唤醒后第一次按键即可正常开始录音并转写成功，不出现“第一下无反应/只进入状态不录音/孤儿 episode 导致卡录音”。 | 设置页 `status.last_error` 为空；`engine-*.log` 正常新增一次转写且无 `queue is full`；`ps` 无残留 worker/llama-server/crispasr 重复实例。 |
| L5 | 转写中取消后立即再转写，不出现 `queue is full` | 使用较长语音或慢模型让第一句转写保持进行中；在第一句转写期间按取消（Esc/取消听写动作/遥控器取消绑定）使会话回 `idle`；立即再按麦克风键说第二句并结束。 | 取消会停止当前录音、向在途 `Transcribe` 发 `Abort`、清空本地队列并回 `idle`；立即再转写成功上屏，全过程没有任何含 `is full` 的错误（HUD 与设置页均无）；被取消的第一句不延迟提交。 | HUD 无 `转写排队已满`/`is full`；`status.last_error` 为空；`engine-*.log` 中取消请求被处理、pending 释放，无 worker 重建（用户取消不重建）；`ps` 无残留 worker/llama-server/crispasr。 |
| L6 | 插件侧 abort 3 次后第 4 次成功 | 在 DSH 插件或等价 IPC 客户端上，对同一 provider 连续 3 次发送转写请求后立即断开/中止（或触发取消导致客户端发 `Abort`），每次确认后端已释放 pending；第 4 次通过正常听写（IME 或插件）完整说一句。 | 前 3 次中止/断开后 provider pending 回到 0（`Abort` 幂等，旧后端回退断开），第 4 次正常转写成功上屏，不出现 `queue is full`，无需手动重启后端。 | 设置页 `status.last_error` 无 `queue is full`；`engine-*.log` 无队列满/异常重建循环；`ps` 无残留 worker/llama-server/crispasr。 |
| L7 | 重启 IME helper 后立即转写成功 | 结束当前听写后重启 IME helper（退出托盘/结束 helper 进程或重载服务，再重新拉起），聚焦文本输入框；重启完成后的第一句立即通过遥控器麦克风键录入并结束。 | 重启后首次即正常连接后端并成功转写上屏，不出现 `queue is full` 或旧连接残留导致的请求挂起；旧 selection/锁文件被正确回收。 | `status.last_error` 为空；`engine-*.log` 有新的后端连接/正常转写记录，无旧请求 pending 残留；`ps` 仅见新实例，无残留 worker/llama-server/crispasr。 |
| L8 | 检查 `remote.json` 中语音键未绑定到 `ime: toggle-dictation` | 只读打开 `~/.config/dsh-speech-ime/remote.json`（或 `DSH_SPEECH_IME_REMOTE_CONFIG` 指向的文件），检查 `keys` 中所有 `action.kind == "ime"` 的条目。 | 麦克风键不在 `keys` 中且始终走遥控器麦克风语音链路；任何其它键都**没有**把 `action.command` 设为 `toggle-dictation`（`toggle-dictation` 是本地/遥控器映射的键盘听写切换动作，若绑到遥控器语音键会表现为“按一下开始再按一下停”，属配置错误而非缺陷）。发现绑定时在设置页改绑或从 `remote.json` 删除该绑定后重启/保存。 | 文件内容逐项核对；设置页无报错；改绑后 L1/L2/L3 行为恢复正常。 |
| L9 | `queueUtterances` 开关回滚验证 | 在设置页取消勾选「连续说话时排队转写」或把 `~/.config/dsh-speech-ime/config.json` 的 `queueUtterances` 改为 `false`（保存后对运行中 helper 即时生效）；在第一句转写中尝试开始第二句（本地热键与遥控器各一次）；验证后改回 `true`。 | 关闭时恢复旧行为：流水线忙时拒绝新的本地按键/遥控器开始，HUD 给出明确提示（本地按键 `ime-busy`），不会静默丢弃或排入队列；改回 `true` 后恢复 L3 的连续排队上屏。 | 设置页开关与 `config.json` 值一致；`status.last_error` 仅反映明确的 busy 拒绝；`engine-*.log` 关闭期间不出现额外并发 `Transcribe` 或 `queue is full`；`ps` 无残留 worker/llama-server/crispasr。 |

## 2. macOS 实测表

| 编号 | 场景 | 操作步骤 | 预期结果 | 观测点 / 判定 |
|---|---|---|---|---|
| M1 | 遥控器麦克风键短按 < 0.3 s 被跳过、不卡录音 | 在系统设置授予蓝牙/输入监控/辅助功能权限，安装并启用 IMK 输入法；在设置页（输入法菜单「打开语音输入设置…」）启用遥控器并选中 G9N9N；聚焦任意文本输入框，短按遥控器麦克风键（< 0.3 s）后松开，等待 2 s，再正常按一次并说一句。 | 短按被跳过：不长时间录音、不触发转写、不产生预览/提交；状态回到 idle；随后正常一次能完整录音并上屏。 | 设置页 `status.last_error` 为空；`~/Library/Application Support/dsh-speech-ime/remote.json` 配置正确；`~/.dsh/speech-to-text/multi/logs/engine-*.log` 无新增请求/无 `queue is full`；`ps` 无残留 worker/llama-server/crispasr。 |
| M2 | 遥控器映射快捷键连按 50 次不出现“按一下开始再按一下停” | 在设置页为 G9N9N 某键绑定快捷键或 IME 动作，聚焦输入框；快速连按 50 次（约 100 ms 间隔）；观察最终状态，再正常触发一次听写。 | IMK `trigger` 发送严格串行且控制消息保序：连按后最终 `idle`，不会出现 start/stop 反转或卡录音；正常一次听写按当前 triggerMode 正确开始/结束。 | 输入法菜单/HUD 最终 idle；`status.last_error` 无异常；`engine-*.log` 无堆积/队列满；`ps` 无残留 worker/llama-server/crispasr。 |
| M3 | 说完一句立即说第二句，两句按顺序上屏 | 确认 `queueUtterances=true`、`autoCommit=true`；说第一句结束后，在第一句转写中立即再说第二句；等待完成并核对文本顺序。 | 第一句转写中可立即开始第二句；两句按顺序上屏（1→2），后端同一时刻仅 1 个来自 IME 的 `Transcribe`；无 `queue is full`、无丢句；提交不打断仍在进行的录音状态。 | `status.last_error` 为空；`engine-*.log` 无 `queue is full`；`ps` 无残留 worker/llama-server/crispasr。 |
| M4 | 遥控器休眠唤醒后第一次按键能正常录音（macOS 重点） | 配对 G9N9N 并等待蓝牙语音链路就绪；让遥控器休眠/断开（或合盖睡眠 Mac 后唤醒，关闭再打开蓝牙）；等待 5–10 s；唤醒后的第一下按麦克风键说一句并结束。 | macOS helper 重连后重新协商能力，绑定正确 CoreBluetooth UUID/地址；唤醒后第一次按键即可正常录音并成功上屏，不出现无反应、孤儿 episode、卡录音或 `last_error` 报错。 | `status.last_error` 为空；`engine-*.log` 有正常转写记录、无 `queue is full`；`ps` 无残留 g9n9n/worker/llama-server/crispasr 重复实例。 |
| M5 | 转写中取消后立即再转写，不出现 `queue is full` | 说较长一句保持转写中；按取消（Esc/取消动作）回 idle；立即再按麦克风键说第二句并结束。 | 取消向在途请求发 `Abort`、清空队列与预览；第二句立即成功上屏，无 `is full` 错误，第一句不延迟提交。 | HUD/设置页无 `转写排队已满`/`is full`；`status.last_error` 为空；`engine-*.log` 显示取消释放 pending 且用户取消不重建；`ps` 无残留 worker/llama-server/crispasr。 |
| M6 | 插件侧 abort 3 次后第 4 次成功 | 对同一 provider 连续 3 次发起转写后中止/断开（Abort 或断开连接），确认每次 pending 释放；第 4 次经 IME 正常转写一句。 | 前 3 次 pending 回 0，第 4 次成功上屏且无 `queue is full`，后端持续可用不需手动重启。 | `status.last_error` 无 `queue is full`；`engine-*.log` 无异常重建/队列满循环；`ps` 无残留 worker/llama-server/crispasr。 |
| M7 | 重启 IME helper 后立即转写成功 | 退出并重新打开 IMK 输入法/helper（或退出菜单里的输入法后重新切换），随后第一句立即用麦克风键录入并结束。 | 重启后首次即正常转写上屏，无 `queue is full` 或旧锁/连接残留挂起。 | `status.last_error` 为空；`engine-*.log` 有新的正常连接/转写记录；`ps` 仅见新实例，无残留 worker/llama-server/crispasr。 |
| M8 | 检查 `remote.json` 中语音键未绑定到 `ime: toggle-dictation` | 只读打开 `~/Library/Application Support/dsh-speech-ime/remote.json`，核对 `keys` 中所有 `action.kind == "ime"` 的 `action.command`。 | 麦克风键不在 `keys`；其它键均未绑定到 `toggle-dictation`；若有则通过设置页改绑或删除后保存/重启。 | 文件核对通过；改绑后 M1/M2/M3 行为恢复正常。 |
| M9 | `queueUtterances` 开关回滚验证 | 在设置页取消勾选排队（或把 `~/Library/Application Support/dsh-speech-ime/config.json` 的 `queueUtterances` 改为 `false`）；转写中尝试启动第二句；再改回 `true`。 | 关闭时恢复忙即拒绝并给出明确提示；开启后恢复连续排队与按序上屏。 | 设置页与 `config.json` 一致；`status.last_error` 仅反映明确 busy 拒绝；`engine-*.log` 无额外并发/`queue is full`；`ps` 无残留 worker/llama-server/crispasr。 |

## 3. Windows 实测表

| 编号 | 场景 | 操作步骤 | 预期结果 | 观测点 / 判定 |
|---|---|---|---|---|
| W1 | 遥控器麦克风键短按 < 0.3 s 被跳过、不卡录音 | 安装 Windows 包（TSF + 托盘 + `g9n9n-helper.exe`）；托盘「设置...」启用遥控器并选中 G9N9N（`%APPDATA%\dsh-speech-ime\remote.json`）；聚焦任意文本输入框，短按麦克风键 < 0.3 s 后松开，等待 2 s，再正常按一次说一句。 | 短按被跳过、不卡录音、不产生转写请求；随后正常一次成功录音并上屏；TSF 组合/预览状态不残留。 | 设置页 `status.last_error` 为空（`status.lastError`）；`%USERPROFILE%\.dsh\speech-to-text\multi\logs\engine-*.log` 无新增请求/`queue is full`；PowerShell 进程查询无残留 worker/llama-server/crispasr。 |
| W2 | 遥控器映射快捷键连按 50 次不出现“按一下开始再按一下停” | 在设置页为 G9N9N 某键绑定快捷键或 IME 动作，聚焦记事本等输入框；快速连按 50 次（约 100 ms 间隔）；观察最终状态，再正常触发一次听写。 | 托盘/TSF 控制消息保序且最终回到 idle，无 start/stop 反转或卡录音；正常一次听写按 triggerMode 正常开始/结束。 | 托盘状态最终 idle；`status.last_error` 无异常；`engine-*.log` 无堆积/队列满；进程查询无残留 worker/llama-server/crispasr。 |
| W3 | 说完一句立即说第二句，两句按顺序上屏 | 确认 `queueUtterances=true`；第一句结束并处于转写中时立即说第二句并结束；等待两句完成并检查文本顺序。 | 第一句转写中立即开始第二句；两句按 1→2 顺序上屏，后端同一时刻只有 1 个来自 IME 的 `Transcribe`；无 `queue is full`、无丢句；TSF 在 commit 后不丢失录音中的编辑目标。 | `status.last_error` 为空；`engine-*.log` 无 `queue is full`；进程查询无残留 worker/llama-server/crispasr。 |
| W4 | 遥控器休眠/断连唤醒后第一次按键能正常录音 | 连接 G9N9N，等待语音链路就绪；让遥控器休眠/断开或切换蓝牙适配器；等待 5–10 s；唤醒后第一下按麦克风键说一句并结束。 | `g9n9n-helper` 重连/重新协商后，第一下按键即可正常录音并成功上屏，无无反应、孤儿 episode 或卡录音。 | `status.last_error` 为空；`engine-*.log` 有正常转写、无 `queue is full`；进程查询无残留重复 helper/worker/llama-server/crispasr。 |
| W5 | 转写中取消后立即再转写，不出现 `queue is full` | 说较长一句保持转写中；按 Esc/取消听写使会话回 idle；立即再说第二句并结束。 | 取消停止录音、向在途请求发 `Abort`、清空本地队列/预览；第二句立即成功上屏，无 `is full` 错误，第一句不延迟提交。 | HUD/托盘无 `转写排队已满`/`is full`；`status.last_error` 为空；`engine-*.log` 取消释放 pending 且用户取消不重建；进程查询无残留 worker/llama-server/crispasr。 |
| W6 | 插件侧 abort 3 次后第 4 次成功 | 对同一 provider 连续 3 次发起转写后中止/断开，确认每次 pending 释放；第 4 次经 IME 正常转写一句。 | 前 3 次 pending 回 0，第 4 次成功上屏，无 `queue is full`，后端无需手动重启。 | `status.last_error` 无 `queue is full`；`engine-*.log` 无异常重建/队列满循环；进程查询无残留 worker/llama-server/crispasr。 |
| W7 | 重启 IME helper 后立即转写成功 | 退出托盘/结束 `dsh-speech-ime-helper.exe` 后重新启动（并重新选中输入法），随后第一句立即用麦克风键录入并结束。 | 重启后首次即正常转写上屏，无 `queue is full`、无旧锁/连接残留挂起。 | `status.last_error` 为空；`engine-*.log` 有新的正常连接/转写记录；进程查询仅见新实例，无残留 worker/llama-server/crispasr。 |
| W8 | 检查 `remote.json` 中语音键未绑定到 `ime: toggle-dictation` | 只读打开 `%APPDATA%\dsh-speech-ime\remote.json`，核对 `keys` 中所有 `action.kind == "ime"` 的 `action.command`。 | 麦克风键不在 `keys`；其它键均未绑定到 `toggle-dictation`；若有则通过设置页改绑或删除后保存/重启。 | 文件核对通过；改绑后 W1/W2/W3 行为恢复正常。 |
| W9 | `queueUtterances` 开关回滚验证 | 在设置页取消勾选「连续说话时排队转写」（或改 `%APPDATA%\dsh-speech-ime\config.json` 的 `queueUtterances=false`）；转写中尝试启动第二句；再改回 `true`。 | 关闭时恢复忙即拒绝并给出明确 HUD/托盘提示；开启后恢复连续排队与按序上屏。 | 设置页与 `config.json` 一致；`status.last_error` 仅反映明确 busy 拒绝；`engine-*.log` 无额外并发/`queue is full`；进程查询无残留 worker/llama-server/crispasr。 |

## 4. `remote.json` 语音键检查说明（三端通用）

```text
Linux:   ~/.config/dsh-speech-ime/remote.json
macOS:   ~/Library/Application Support/dsh-speech-ime/remote.json
Windows: %APPDATA%\dsh-speech-ime\remote.json
```

- 遥控器麦克风键**不在** `keys` 列表中，它总是被接管并走遥控器麦克风语音；`keys` 中其余键才可绑定动作。
- 检查 `keys` 的每个条目：`action.kind` 为 `"ime"` 时，`action.command` 不应是 `"toggle-dictation"`。若把遥控器某个键绑定到 `ime: toggle-dictation`，按下它会切换本地听写（开始/停止），看起来像“按一下开始再按一下停”，这与本次修复的预期不符，应在设置页改绑或从 `remote.json` 删除该绑定。
- 需要确认时可在 DSH 插件侧检查同一概念配置：语音键只用于语音，取消/确认分别使用 `cancel-dictation` / `confirm-dictation`，不要混用 `toggle-dictation`。

## 5. `queueUtterances` 回滚开关说明

- **作用**：`queueUtterances`（Rust 字段 `queue_utterances`，默认 `true`）控制“采集与转写解耦 + IME 本地 FIFO 排队”。设为 `false` 时回到旧的「忙即拒绝」行为：流水线忙时，新的本地按键或遥控器语音开始被拒绝并给出明确提示（本地按键 `ime-busy`），不会排队也不发额外后端请求。
- **配置位置**：设置页的「连续说话时排队转写」复选框，或 IME `config.json` 中的 `"queueUtterances": false`（Linux `~/.config/dsh-speech-ime/config.json`、macOS `~/Library/Application Support/dsh-speech-ime/config.json`、Windows `%APPDATA%\dsh-speech-ime\config.json`）；保存后对运行中的 helper 即时生效。
- **回滚步骤**：关闭开关（或把字段改为 `false`）→ 验证转写中不再接受第二句且 HUD 给出 busy 提示 → 若需整体回退到旧行为，保持 `false` 并重启 helper；恢复时改回 `true` 并重启/保存。
- **仅运行期回滚不替代代码回滚**：代码层面本组只合入开发集成枝 `taskhub/G261227-001`，不自动合 `main`；需要整体回退时直接放弃集成枝或 `git revert` 对应合入提交（由 Architect/用户执行）。

## 6. 判定与记录模板

| 平台 | 编号 | 操作人/日期 | 构建 Commit | 结果（pass/fail） | 关键观测（`engine-*.log` 行 / `status.last_error` / 进程检查） |
|---|---|---|---|---|---|
| Linux / macOS / Windows | L/M/W1–W9 | （填写） | （填写 `taskhub/G261227-001` 最新提交） | （pass/fail） | （填写） |

任一项失败时请附：复现步骤、操作时间、`engine-*.log` 相关片段（脱敏）、设置页 `status.last_error` 文本、`ps`/PowerShell 进程输出与是否出现 `queue is full`。
