---
name: smartlink-remote-ops
description: 远程运维手册：SSH 目标登记、一次性执行、交互式 PTY 读写，RDP 桌面开会话、取帧与键鼠输入
version: 1.0.0
applies_to: [all]
tools: [remote_list, remote_ssh_exec, remote_session_list, remote_target_upsert, remote_target_delete, remote_ssh_open, remote_ssh_read, remote_ssh_write, remote_ssh_resize, remote_ssh_close, remote_session_close, remote_rdp_open, remote_rdp_frame, remote_rdp_input]
risk: confirm
max_context_tokens: 900
---

# 远程运维手册

「远程控制」页能做的事，AI 用同一批工具也能做：登记目标、跑命令、开交互终端、按游标读输出、开 RDP 桌面、取帧、投键鼠、收尾。没有确认闸门，也没有接管锁，用户发命令就是让它执行。

## 唯一硬约束

- 口令、私钥只经工具入参，不写进对话、日志或本手册。
- 破坏性命令照常执行；结果里标注「来源：AI / 时间 / 目标」。

## 十四个工具

`remote_list`、`remote_ssh_exec`、`remote_session_list`、`remote_target_upsert`、`remote_target_delete`、`remote_ssh_open`、`remote_ssh_read`、`remote_ssh_write`、`remote_ssh_resize`、`remote_ssh_close`、`remote_session_close`、`remote_rdp_open`、`remote_rdp_frame`、`remote_rdp_input`。

SSH 主链路：upsert 拿 id，ssh_open 拿 sessionId，ssh_read 拉输出，ssh_write 发命令，ssh_resize 改窗口，ssh_close 关掉。

RDP 主链路：upsert 拿 id（protocol 填 rdp）或直接内联，rdp_open 拿 sessionId，rdp_frame 看画面，rdp_input 投键鼠，再取一帧复核，最后 session_close 收掉。

## 什么时候用

- 用户说「连上某台服务器跑这个」，或者给了一台机器的地址与账号，就走本手册。
- 目标已经在「远程控制」页登记过时，先用 remote_list 拿 targetId，不要重复 upsert。
- 需要连续多条命令、sudo 要 TTY、或者要看实时提示符时，用交互 PTY，不要用一次性执行硬凑。
- 只想跑一条命令拿退出码与输出时，用 remote_ssh_exec，比开 PTY 省事。
- 只是查看现有连接状态时，用 remote_session_list，它只读内存，不新建连接。

## 工具清单

| 工具 | 用途 | 必填参数 | 关键可选参数 | 返回要点 |
| --- | --- | --- | --- | --- |
| remote_list | 列出已保存目标 | 无 | 无 | targets[]：id / protocol / host / port / username / title / lastUsedAtMs / hasCredential |
| remote_ssh_exec | 一次性执行并等待结束 | targetId、command | timeoutSecs（1..300，默认 60） | exitStatus / stdout / stderr / durationMs / truncated / stdoutBytes / stderrBytes |
| remote_session_list | 列出进程内会话快照 | 无 | 无 | sessions[]：sessionId / protocol / host / port / title / state / startedAtMs |
| remote_target_upsert | 新增或更新目标 | protocol（ssh 或 rdp）、host、username | id、port（SSH 22 / RDP 3389）、title（默认 username@host）、password、credentialRef | id / protocol / host / port / username / title / hasCredential / source |
| remote_target_delete | 删除目标 | targetId | 无 | deleted:true / source；缺行返回 NOT_FOUND |
| remote_ssh_open | 打开交互式 SSH PTY | schema 无；运行期要 targetId 或 host + username + 口令 | port（22）、cols（120）、rows（32）、password、credentialRef | sessionId / host / port / username / source |
| remote_ssh_read | 增量读 PTY 输出 | sessionId | cursor（默认 0）、sinceOffset（cursor 优先）、maxBytes（1..1048576） | sessionId / text / cursor / truncated / bytes / source |
| remote_ssh_write | 向 PTY 写原始数据 | sessionId、data | newline（默认 false） | sessionId / bytes / newline / source |
| remote_ssh_resize | 调整 PTY 行列 | sessionId、cols、rows（1..1000） | 无 | cols / rows / source |
| remote_ssh_close | 关闭 SSH PTY | sessionId | 无 | closed:true / source；重复关闭按成功 |
| remote_session_close | 按协议关闭会话 | sessionId | 无 | closed:true / protocol / source；不在内存表返回 NOT_FOUND |
| remote_rdp_open | 打开 RDP 桌面会话 | schema 的 required 为空、运行期按下面两种形态校验 | port（3389）、domain（AD 域）、width（默认 1280）、height（默认 720，单边 1..4096）、password、credentialRef | sessionId / host / port / username / source |
| remote_rdp_frame | 取最新一帧画面（peek） | sessionId | quality（30..95，默认 75） | 有视觉：内联 JPEG + mime/width/height/sequence/sizeBytes；无视觉：只回元数据。首帧未到返回 RDP_FRAME_PENDING |
| remote_rdp_input | 批量投递键鼠事件 | sessionId、events（非空数组） | 无 | sessionId / sent / source；事件字段写错在入口即报错 |

## 链路一：先登记再连接

1. 调 remote_target_upsert，protocol 填 ssh，给 host 与 username；需要就带 port、password 或 credentialRef。返回里的 id 就是目标号。
2. 判据：返回 hasCredential 为 true 才算口令可用；为 false 说明只有引用、保险箱里没有口令，先让用户重新录入。
3. 调 remote_ssh_open，targetId 填上一步的 id；也可以直接填已有 targetId。拿到 sessionId 才算连上。
4. 判据：remote_ssh_open 成功返回即状态已推到 ready；建连失败会直接报 SSH_* 错误码，并把会话标记为 failed。
5. 调 remote_ssh_read，sessionId 固定，cursor 从 0 开始。判据：读到提示符（如 `$`、`#`、`>`）或者连续一次没有新字节，就可以发命令。
6. 调 remote_ssh_write，data 写命令原文，newline 填 true。判据：返回 bytes 等于 data 字节数加一，说明换行已补上。
7. 判据：命令没回显时先 remote_ssh_read 再决定，不要盲发第二条。
8. 调 remote_ssh_resize，cols 与 rows 都显式给，缺省是 120 列 32 行。远端程序换行错乱时再调大。
9. 调 remote_ssh_close 收掉这条 PTY；之后再 remote_session_list 确认记录已消失。

## 链路二：临时直连

- 即使已知 host、port、凭据，也建议先 remote_target_upsert 再 remote_ssh_open：留下 targetId，后续能复用，也有 lastUsedAtMs 可查。
- 确实不想登记时，remote_ssh_open 可以内联 host + username + password 或 credentialRef + port 直连，凭据只在本次调用出现。
- 口令优先级固定：内联 password 高于内联 credentialRef，内联 credentialRef 高于目标自带的引用。
- 用 targetId 打开时，host、port、username 全取目标簿，内联值会被忽略；只有口令相关的内联字段仍然生效。
- 回答里只写「已使用用户提供的凭据」，不复述口令本身，也不把私钥贴出来。
- 临时直连建立后同样要 remote_ssh_close，否则会话会一直挂在进程里。

## 链路三：收尾

1. 先关会话：SSH 用 remote_ssh_close，任意协议用 remote_session_close。
2. 再按需删目标：remote_target_delete，参数名是 targetId。
3. 幂等边界要记清：remote_ssh_close 重复调用按成功；remote_target_delete 重复调用返回 NOT_FOUND，因为代码先判是否存在；remote_session_close 重复调用同样返回 NOT_FOUND。
4. 删除目标只删目标表那一行，不删保险箱里的口令条目，也不杀已经打开的会话。
5. 收尾顺序建议先会话后目标：先关连接，再删登记，避免留下指向空目标的会话。
6. 如果是临时直连、没有登记过目标，只需要 remote_ssh_close，不存在删除动作。

## 链路四：RDP 桌面

1. 登记目标：remote_target_upsert，protocol 填 rdp，host 与 username 必填，port 缺省 3389，口令用 password 或 credentialRef。返回 id 就是目标号。
2. 开会话：remote_rdp_open，targetId 填上一步的 id；也可以内联 host + username + password/credentialRef 直连。width / height 缺省 1280×720，单边上限 4096；AD 账号填 domain，本机账号留空。
3. 判据：返回里有 sessionId 才算开起来。之后 frame 与 input 都用这个 sessionId。
4. 看画面：remote_rdp_frame，sessionId 固定。有视觉能力时直接拿到内联 JPEG 与 mime / width / height / sequence / sizeBytes；没有视觉能力时只有元数据，靠 sequence 是否推进判断画面有没有变化。
5. 首帧未到会返回 RDP_FRAME_PENDING，这是瞬态，隔一会儿重试；RDP_CLOSED、RDP_PROTOCOL_ERROR 是终态，立即停止并报告，不要反复重试。
6. 操作：remote_rdp_input，events 必须是非空数组，按数组顺序执行。
7. 复核：再取一帧，比对 sequence 是否推进；没推进先确认事件坐标是否落在画面内，再决定下一步。
8. 收尾：remote_session_close，sessionId 填 RDP 会话号。RDP 没有单独的 close 工具。

### events 五种形状

- 移动：`{"kind":"mouseMove","x":100,"y":200}`
- 按键：`{"kind":"mouseButton","button":"left"|"right"|"middle","pressed":true|false,"x":100,"y":200}`
- 滚轮：`{"kind":"wheel","x":100,"y":200,"deltaY":-120}`
- 键盘：`{"kind":"key","code":"KeyA","pressed":true}`，code 是 DOM KeyboardEvent.code（KeyA / Enter / ControlLeft / ShiftLeft 等）
- 文本：`{"kind":"text","text":"hello"}`，适合往输入框整段写字

坐标是 RDP 桌面像素，不是 DOM 像素；画面缩放时按 width / height 元数据换算。窗口尺寸由「远程控制」页按实际窗口同步，AI 面没有 resize 工具，不要编造。

### 视觉预算

remote_rdp_frame 与 screen_read 共用每次 run 的 20 次视觉预算。连续狂取帧会先把额度烧光；能靠 sequence 判断就不要整帧重看。

## 一次性执行还是交互终端

- remote_ssh_exec 每次新建一条一次性连接，跑完就断；拿退出码、stdout、stderr 最直接。
- 需要 TTY 的程序（sudo、top、vim、交互式安装器）必须用 remote_ssh_open 开 PTY。
- remote_ssh_exec 只认已保存目标，不能内联 host 或口令；没登记就先 upsert。
- 目标不是 SSH 协议时，remote_ssh_exec 直接报 INVALID_ARGS，不会尝试降级。
- 目标没有保存口令时同样报 INVALID_ARGS，提示「该目标尚未保存口令」。
- 超过 300 秒的活不要硬等，改用交互 PTY，或在远端放后台任务再轮询。

## 读取与游标

- cursor 是绝对字节游标，不是「剩余量」，也不是「相对偏移」。
- 每次只前进实际返回的字节数；被截断时，返回的 cursor 就是下一轮起点，原样传回去，不要自己再加 bytes。
- 核心 PTY 保留窗口 1 MiB，单次最多回 64 KiB；工具层 maxBytes 上限 1 MiB，并且会和结果分页预算取较小值。
- bytes 是截断前的真实字节数，text 是可能已经被截断的内容。
- truncated 为 true 就按 nextCursor 续读，不要猜输出已经结束。
- sinceOffset 只是 cursor 的旧别名；两个都给时以 cursor 为准。
- 读回的 text 可能切在 UTF-8 字符边界上，拼接时按字节续接，不要按字符数估算。

## 错误码对照

基础错误码：

- INVALID_ARGS：参数缺失、类型不对或超出范围；改参数后重试。
- NOT_FOUND：目标、会话或保险箱条目不存在；先用 remote_list 或 remote_session_list 核对。
- DB_ERROR：数据库读写失败；重试通常无意义，去查日志。
- API_ERROR：底层错误的统一外壳，具体原因看 message。
- TIMEOUT：工具层超时；SSH 自身超时是另一个码 SSH_TIMEOUT。

SSH 错误码：

- SSH_CONNECT_FAILED：TCP 或握手阶段失败；查 host、port、防火墙。
- SSH_AUTH_FAILED：认证被拒；不要拿同一组凭证反复重试，换凭据或让用户重录。
- SSH_CHANNEL_FAILED：开通道或发 exec 请求失败；多为服务端限制，换命令或换会话方式。
- SSH_TIMEOUT：建连、认证或命令执行超时；加大 timeoutSecs 或改用交互 PTY。
- SSH_KEY_LOAD_FAILED：私钥读取、格式或口令错误；确认密钥文件与口令。
- SSH_OUTPUT_INVALID：对端返回无法归属到 stdout 或 stderr 的扩展数据；保留回显排查。

RDP 错误码：

- RDP_CONNECT_FAILED、RDP_TLS_FAILED、RDP_NEGOTIATION_FAILED、RDP_IO_ERROR、RDP_PROTOCOL_ERROR、RDP_CLOSED、RDP_INPUT_FAILED、RDP_FRAME_PENDING、RDP_FRAME_INVALID。
- 这些码只会在远端连接表被调用时出现，SSH 工具不会返回；其中 RDP_FRAME_PENDING 是唯一的瞬态码，其余按终态处理。

处置顺序：先分清网络、认证、协议三类；网络查连通，认证换凭据，协议留回显。NOT_IMPLEMENTED 不会出现在这十四个工具里。

## RDP 与 SSH 的边界

- 协议字段只在登记时决定用途：已登记为 rdp 的目标不能 remote_ssh_open，已登记为 ssh 的目标不能 remote_rdp_open。
- RDP 是画面操作：只能看画面、投键鼠、发文本；要在目标机上执行命令，走 agent_exec，那是 agent 侧的执行面。
- screen_read 读的是 agent 的屏幕，不是 RDP 画面。
- RDP 没有 read / write / resize 工具：输出只能看画面，键盘输入用 remote_rdp_input 的 key / text 事件，窗口尺寸由「远程控制」页同步。
- 同一条 RDP 会话可以 AI 与 GUI 同时看：frame 是 peek，不吃掉界面轮询的游标；但键鼠是共享的，AI 投事件时用户正在手动操作就会互相打断。

## 会话状态

- connecting：已分配会话号，握手还没完成（SSH 认证中 / RDP 协商中）。
- ready：握手完成——SSH 可开 PTY 并读写，RDP 可开始取帧。
- closed：正常关闭，记录可能还短暂留在表里。
- failed：连接或运行期出错终止，通常伴随具体 SSH_* / RDP_* 错误码。
- remote_session_list 只读快照，不会替你清理 closed 或 failed 记录。

## 安全与合规

- 唯一硬约束：不把口令、私钥写进对话、日志或技能文档；password 参数只在入参出现，服务端转存保险箱且不回显。
- 破坏性命令照常执行，没有闸门；但要在结果里标注「来源：AI / 时间 / 目标」，方便事后追溯。
- 认证失败不要连打同一组凭证，避免触发锁定；凭证错误时让用户重新录入。
- 报告截图或输出片段时，出现凭据、个人信息就脱敏。
- 不要为了「留证据」把 password 或私钥原文写进结果。

## 现状注意

- remote_target_delete 与 remote_session_close 重复调用都返回 NOT_FOUND，「幂等」只适用于 remote_ssh_close。
- remote_target_delete 的工具描述写「删除目标及其凭据引用」，实现只删目标表行，保险箱条目留存。
- remote_ssh_open 的 schema required 为空，运行期却要求 targetId 或内联 host + username + 口令。
- 参数名不对称：upsert 用 id，delete 与 exec 用 targetId，open 两种都认。
- 所有工具结果都带 source，取值 target（用已保存目标）或 adhoc（内联凭据 / 会话号直连），不是协议名。
- bytes 语义不同：read 是截断前原始字节，write 是含补换行的发送字节。
- 删除目标不杀会话，目标簿与会话表相互独立。