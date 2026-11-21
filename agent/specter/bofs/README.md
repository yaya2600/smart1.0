# Specter BOF 源码目录

这里放**本项目自己的 BOF（Beacon Object File）源码**，每个功能一个子目录：

```
bofs/
  clipboard/
    clipboard.c
  screenshot/
    screenshot.c
```

## 为什么是 .c 而不是 .rs

BOF 的本质是一块 **x86-64 COFF 目标文件**：智能体把 `.o` 的字节直接映射进内存、
修好重定位、再调入口函数。Rust 编不出「不带标准库、只依赖 Beacon API、
没有 CRT 依赖」的 COFF，所以这里统一用 C。

## 怎么编译

在仓库根目录：

```powershell
pwsh -File agent\specter\bofs\build-bof.ps1
```

脚本会：

1. 找 `x86_64-w64-mingw32-gcc`（mingw-w64 工具链）；
2. 扫 `bofs/*/*.c`，每个编成同目录下的 `.o`；
3. 任何一条编译失败都以非零退出码退出，并打印原始错误。

手动单编：

```bash
x86_64-w64-mingw32-gcc -c -O2 -o bofs\clipboard\clipboard.o bofs\clipboard\clipboard.c
```

**不要加 `-shared`**：那会产出 DLL；BOF 要的是可重定位的 `.o`（COFF object）。

## 怎么用

`.o` 的原始字节就是 `CommandInlineExecute` 的 `bof_file_id` 内容：

- 界面「脚本」页上传 `.o`；
- 或者把 `.o` 上传成 memfile，再用 `inline-execute <name> <args>`。

导出函数必须用 `__declspec(dllexport)` 吗？不需要——COFF 的入口由
`.o` 里的符号名指定，命令行里写的函数名就是符号名。

## 可以调用的 API

- Beacon 原生：`BeaconDataParse` / `BeaconDataInt` / `BeaconOutput` /
  `BeaconPrintf` / `BeaconIsAdmin` / `BeaconUseToken` / `BeaconRevertToken` …
- 本项目桥接：`SlJobStopRequested()` —— 长循环 BOF 每轮调用，返回 1 表示
  操作员要求停止，应立即保存现场后返回。

链接器把 C 里的 `BeaconOutput(...)` 变成 `__imp_BeaconOutput` 重定位，
加载器按 `__imp_` 前缀查本项目的函数指针表。