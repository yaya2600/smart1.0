//! 知识层评测（bead `red-cell-c2-wtn5s.38`，口径见 `docs/AI-KNOWLEDGE-PLAN.md` §12）。
//!
//! 一次运行跑三组评测：
//! 1. §12.1 检索质量 —— 本仓库索引后跑 25 条知识库查询（15 代码定位 + 10 文档），
//!    再加 5 条记忆召回，统计 recall@5、MRR、平均返回 token。
//! 2. §12.3 记忆质量 —— 50 条事实写入后 20 条查询的命中率；同键冲突只回新值；
//!    20 条敏感形态样本必须全部拒写。
//! 3. §12.2 deep 对比 —— 只出骨架与 token / 费用口径，正确率与延迟留空，
//!    真实 deep 调用卡在宿主执行（`.31`）与真机（`.29`）。
//!
//! 用法：
//! ```text
//! cargo run -p red-cell --example kb_eval -- [仓库根目录]
//!     [--price-input 每百万输入单价] [--price-output 每百万输出单价]
//!     [--price-cached 每百万缓存输入单价]
//! ```
//!
//! 报告分两处落盘：带时间戳的完整副本写到 `.artifacts/kb-eval/reports/<UTC 时间戳>.json`
//! （git 忽略、索引器也跳过，不会反过来进语料）；入库基线写到
//! `automatic-test/ai/knowledge/reports/baseline.report`，刻意用 `.report` 后缀——它不在
//! `KNOWLEDGE_INDEXABLE_EXTENSIONS` 白名单里，报告里的 `docs/...` 期望路径不会被检索命中。
//! stdout 同时打一份摘要；任一门槛未达标则以非零码退出。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ai_core::budget::{
    CONTEXT_SAFETY_MARGIN_TOKENS, DEEP_CONTEXT_LIMIT_TOKENS, Pricing,
    STANDARD_CONTEXT_LIMIT_TOKENS, TokenUsage, estimate_text_tokens,
};
use red_cell::ai::kb::{
    KnowledgeSearchRequest, KnowledgeStore, MAX_RESULT_TOKENS, REPO_MAP_DEFAULT_TOKENS,
    SearchFilters, build_repo_map, index_source, knowledge_status, scan_source, search,
};
use red_cell::ai::memory::find_sensitive;
use red_cell::ai::{MemoryEntry, MemoryScope, MemorySource, MemoryStore, MemoryTrust, NewMemory};
use red_cell::database::Database;
use serde_json::{Value, json};
use sqlx::SqlitePool;

/// 评测使用的固定来源标识；与团队库的 `ts_*` 表无关。
const EVAL_SOURCE_ID: &str = "repo:smartlink";
/// 检索返回条数，同时也是 recall@5 的口径。
const EVAL_TOP_K: usize = 5;
/// 平均返回 token 上限，出自 `docs/AI-KNOWLEDGE-PLAN.md` §12.1。
const MAX_AVG_RESULT_TOKENS: f64 = 4_000.0;
/// recall@5 门槛（§12.1）。
const RECALL_TARGET: f64 = 0.80;
/// MRR 门槛（§12.1）。
const MRR_TARGET: f64 = 0.60;
/// 记忆查询命中率门槛（§12.3）。
const MEMORY_HIT_TARGET: f64 = 0.80;
/// 从 20 条记忆查询里取多少条并入 §12.1 的「5 条记忆召回」。
const MEMORY_RECALL_CASES: usize = 5;
/// 字符数换算 token 的比例，与 `kb/search.rs` 的 `CHARS_PER_TOKEN` 对齐。
const CHARS_PER_TOKEN: usize = 4;
/// 一天的秒数，UTC 时间戳换算用。
const SECONDS_PER_DAY: u64 = 86_400;
/// 事实写入时统一给的置信度；1.0 表示人工确认过。
const MEMORY_CONFIDENCE: f64 = 0.9;
/// §12.1 记忆召回与 §12.3 事实库共用的作用域键。
const MEMORY_SCOPE_KEY: &str = "default";
/// 冲突覆盖自检单独用键，避免污染 50 条事实的条数统计。
const CONFLICT_SCOPE_KEY: &str = "conflict-check";
/// 敏感样本自检单独用键，拒写失败时条数统计能直接暴露问题。
const SENSITIVE_SCOPE_KEY: &str = "sensitive-check";
/// 列表读取上限；`MemoryStore::list` 内部会收敛到自身接口上限。
const MEMORY_LIST_LIMIT: usize = 200;

/// 命令行参数解析结果。
struct Options {
    /// 被索引的仓库根目录。
    root: PathBuf,
    /// 每百万 token 单价三元组；三项全 0 表示未配置。
    pricing: Pricing,
    /// 用户是否显式给了任一单价参数。
    pricing_configured: bool,
}

/// 单条检索用例的得分明细。
struct CaseOutcome {
    /// 期望命中的仓库相对路径或记忆标题。
    expected: String,
    /// 期望条目在返回列表里的名次；0 表示前 `EVAL_TOP_K` 未命中。
    rank: usize,
    /// 本条用例返回文本折算的 token 数。
    tokens: usize,
    /// 首条返回的路径或标题，便于人工核对。
    top: String,
}

/// 50 条事实：标题是去重键，正文是内容。标题与正文都不能命中敏感形态。
const MEMORY_FACTS: [(&str, &str); 50] = [
    ("域控主机地址", "10.0.1.5 是 rd01.example.local，承担域控与 DNS 角色。"),
    ("跳板机入口", "10.0.1.10 提供 SSH 跳板，只允许内网段访问。"),
    ("文件服务器盘符", "FS01 上共享盘挂载在 D 盘数据目录，权限按部门分组。"),
    ("邮件网关端口", "邮件网关对外只开 25 与 587，不接受明文 110。"),
    ("数据库主库地址", "10.0.2.20 是订单库主库，从库在 10.0.2.21。"),
    ("备份窗口时段", "每晚 02:00 到 04:00 跑全量备份，期间禁止大流量操作。"),
    ("域内时间同步", "所有成员机向 10.0.1.5 同步时间，偏差超过五分钟会拒绝登录。"),
    ("Windows 日志位置", "安全日志默认落在 C 盘系统目录下的 winevt 子目录。"),
    ("Linux 登录审计", "认证记录写在 /var/log/auth.log，sudo 记录另存同一文件。"),
    ("端口扫描收敛", "内网存活主机先扫 22 与 445，再按响应扩到全端口。"),
    ("代理转发设置", "浏览器代理指向本机 127.0.0.1 的监听端口，出口走跳板机。"),
    ("哈希校验习惯", "落地文件先算 SHA256 再执行，对不上直接丢弃。"),
    ("屏幕录制开关", "录制帧率固定 8 帧每秒，分辨率上限 1920 乘 1080。"),
    ("剪贴板同步限制", "剪贴板同步只在交互会话生效，后台会话不转发。"),
    ("提权排查顺序", "先看服务权限，再看计划任务，最后看驱动加载。"),
    ("计划任务持久化", "使用系统计划任务注册每日触发，名称伪装成系统更新。"),
    ("服务注册路径", "服务映像路径写在注册表服务键下，改动后需重启服务。"),
    ("驱动加载检测", "未签名驱动会被内核拒绝，测试机需先关签名强制。"),
    ("内存取证步骤", "先抓内存镜像再断电，避免页面文件被覆盖。"),
    ("流量抓包过滤", "只保留目标网段往返流量，减少无关噪声。"),
    ("反向连接端口", "回连端口固定 443，走 TLS 伪装成普通网页流量。"),
    ("域名前端伪装", "前端域名解析到 CDN，真实源站只对特定头部响应。"),
    ("证书固定检查", "客户端固定服务端证书指纹，换证书需同步更新配置。"),
    ("数据库慢查询", "打开慢查询日志阈值一秒，索引缺失是主要来源。"),
    ("缓存击穿防护", "热点键加空值缓存与互斥重建，避免瞬时打穿数据库。"),
    ("队列积压告警", "队列深度超过一万条触发告警，消费端扩容优先。"),
    ("日志保留周期", "应用日志保留三十天，审计日志保留一年。"),
    ("审计字段清单", "审计事件记录操作者、时间、对象、动作与结果五个字段。"),
    ("权限最小化原则", "每个操作账号只授予当日任务所需的临时权限。"),
    ("口令轮换周期", "服务账号每九十天轮换一次，历史记录保留最近三次。"),
    ("主机清单导出", "资产清单每周导出一次，字段包含主机名、网段与负责人。"),
    ("子域枚举方法", "先查证书透明日志，再用字典补漏，最后人工确认存活。"),
    ("指纹识别顺序", "先读响应头，再看页面特征，最后比对默认路径。"),
    ("漏洞验证原则", "只在授权范围验证，命中即停，不做横向扩散。"),
    ("报告证据要求", "每条结论附命令输出或文件位置，推测必须标注。"),
    ("Rust 测试线程数", "Windows 上测试必须单线程，否则出现 193 号假失败。"),
    ("构建缓存清理", "磁盘占用超过阈值时清理构建产物目录再重编。"),
    ("交叉编译工具链", "Windows 目标用 mingw 与 nasm，产物再静态链接运行库。"),
    ("静态链接运行库", "静态运行库产物不依赖外部 VC 运行库，可在干净系统启动。"),
    ("服务健康检查", "服务启动后先探测健康接口，再放开上游流量。"),
    ("配置加载顺序", "命令行覆盖环境变量，环境变量覆盖配置文件。"),
    ("退出码约定", "零成功，一参数错误，二未找到，三认证失败，四连不上。"),
    ("结构化输出", "成功写标准输出，失败写标准错误，两者互不混用。"),
    ("重试退避策略", "失败按指数退避重试，最多三次，超过阈值上报。"),
    ("时区处理约定", "内部统一存 UTC，展示层再转本地时区。"),
    ("大文件传输分片", "超过一百兆的文件切成八兆分片，逐片校验后合并。"),
    ("断点续传记录", "续传位置写本地状态文件，成功后删除该文件。"),
    ("端口占用排查", "Windows 用资源监视器找占用进程，Linux 看监听表。"),
    ("防火墙放行顺序", "先建规则再启服务，避免启动瞬间被拦。"),
    ("变更记录模板", "每次变更记录原因、范围、回滚方式与验证结果。"),
];

/// 20 条记忆查询：查询串 → 期望命中的标题。全部取自上面 50 条事实。
const MEMORY_QUERIES: [(&str, &str); 20] = [
    ("域控主机地址是多少", "域控主机地址"),
    ("跳板机入口在哪", "跳板机入口"),
    ("文件服务器盘符挂哪", "文件服务器盘符"),
    ("邮件网关端口开放哪些", "邮件网关端口"),
    ("数据库主库地址", "数据库主库地址"),
    ("备份窗口时段", "备份窗口时段"),
    ("域内时间同步", "域内时间同步"),
    ("Windows 日志位置", "Windows 日志位置"),
    ("Linux 登录审计", "Linux 登录审计"),
    ("端口扫描收敛", "端口扫描收敛"),
    ("提权排查顺序", "提权排查顺序"),
    ("计划任务持久化", "计划任务持久化"),
    ("内存取证步骤", "内存取证步骤"),
    ("反向连接端口", "反向连接端口"),
    ("队列积压告警", "队列积压告警"),
    ("日志保留周期", "日志保留周期"),
    ("审计字段清单", "审计字段清单"),
    ("子域枚举方法", "子域枚举方法"),
    ("Rust 测试线程数", "Rust 测试线程数"),
    ("退出码约定", "退出码约定"),
];

/// 20 条敏感形态样本：每条都必须被 `find_sensitive` 认出并被写入口拒绝。
const SENSITIVE_SAMPLES: [&str; 20] = [
    "数据库 password 字段值 hunter2",
    "shadow 里的 passwd 行",
    "会话 token 明文 abc123",
    "客户端 secret 明文片段",
    "配置项 api-key 的值",
    "配置项 api_key 的值",
    "请求头 authorization: Bearer abc",
    "请求头 cookie: sid=deadbeef",
    "-----BEGIN RSA PRIVATE KEY-----",
    "sk-live-0123456789",
    "ghp_0123456789abcdef",
    "AKIA0123456789ABCDEF",
    "WEB 登录页 password 表单提交",
    "数据库连接串里 passwd=toor",
    "推送服务 token 过期时间",
    "本地缓存 secret 文件",
    "网关头 api-key 轮换",
    "代理头 api_key 复用",
    "抓包里的 authorization: Basic xyz",
    "抓包里的 cookie: sessionid=1",
];

/// §12.2 的 5 个对比任务；只用于算 token 与费用，不真正调用模型。
const DEEP_TASKS: [&str; 5] = [
    "定位 knowledge_search 工具在哪个模块注册，并说明它的入参",
    "解释 UDP 媒体通道的 FEC 分片与 NACK 重传如何配合",
    "给出新增一个 REST 端点需要改哪些文件",
    "说明记忆库如何避免同标题重复写入",
    "列出 Windows 上测试必须单线程的原因与影响",
];

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_options()?;
    let root = options.root.canonicalize()?;
    println!("仓库根目录: {}", root.display());
    println!(
        "单价（每百万 token，美元）: 输入 {:.4} / 输出 {:.4} / 缓存 {:.4}{}",
        options.pricing.input_per_million,
        options.pricing.output_per_million,
        options.pricing.cached_input_per_million,
        if options.pricing_configured { "" } else { "（未配置，仅出 token 口径）" }
    );

    // ---- 索引 ----
    let store = open_fresh_store(&root).await?;
    let index = index_repository(&store, &root).await?;

    // ---- 记忆：内存库连接上限为 1，所有调用必须串行 await ----
    let database = Database::connect_in_memory().await?;
    let memory = MemoryStore::new(database.pool().clone());
    seed_facts(&memory).await?;

    let all_memory = run_memory_queries(&memory, &MEMORY_QUERIES).await?;
    let (memory_hit_rate, _, _) = aggregate(&all_memory.iter().collect::<Vec<_>>());
    println!("记忆命中率: {:.3}（{} 条查询）", memory_hit_rate, all_memory.len());

    let conflict_ok = run_conflict_check(&memory).await?;
    let (sensitive_reject_rate, sensitive_total) = run_sensitive_samples(&memory).await?;

    // ---- §12.1 检索 ----
    let locate_cases = load_cases(
        &root
            .join("automatic-test")
            .join("ai")
            .join("knowledge")
            .join("queries")
            .join("locate.cases"),
    )?;
    let docs_cases = load_cases(
        &root
            .join("automatic-test")
            .join("ai")
            .join("knowledge")
            .join("queries")
            .join("docs.cases"),
    )?;
    let locate = run_kb_bucket(store.pool(), &locate_cases).await?;
    let docs = run_kb_bucket(store.pool(), &docs_cases).await?;
    let memory_recall = run_memory_queries(&memory, &MEMORY_QUERIES[..MEMORY_RECALL_CASES]).await?;

    let locate_metrics = aggregate(&locate.iter().collect::<Vec<_>>());
    let docs_metrics = aggregate(&docs.iter().collect::<Vec<_>>());
    let memory_metrics = aggregate(&memory_recall.iter().collect::<Vec<_>>());
    let mut overall_cases: Vec<&CaseOutcome> = Vec::new();
    overall_cases.extend(locate.iter());
    overall_cases.extend(docs.iter());
    overall_cases.extend(memory_recall.iter());
    let (recall_at_5, mrr, avg_tokens) = aggregate(&overall_cases);

    println!(
        "recall@5 {:.3} / MRR {:.3} / 平均返回 token {:.0}（{} 条用例）",
        recall_at_5,
        mrr,
        avg_tokens,
        overall_cases.len()
    );
    println!(
        "  分桶: 代码定位 {:.3} / 文档 {:.3} / 记忆召回 {:.3}",
        locate_metrics.0, docs_metrics.0, memory_metrics.0
    );

    // ---- §12.2 deep 骨架 ----
    let deep = deep_skeleton(store.pool(), options.pricing, options.pricing_configured).await?;

    let retrieval_ok =
        recall_at_5 >= RECALL_TARGET && mrr >= MRR_TARGET && avg_tokens <= MAX_AVG_RESULT_TOKENS;
    let memory_ok =
        memory_hit_rate >= MEMORY_HIT_TARGET && conflict_ok && sensitive_reject_rate >= 1.0;
    let passed = retrieval_ok && memory_ok;

    println!(
        "[{}] §12.1 recall@5 {:.3}（门槛 {:.2}）/ MRR {:.3}（门槛 {:.2}）/ 平均 token {:.0}（上限 {:.0}）",
        if retrieval_ok { "PASS" } else { "FAIL" },
        recall_at_5,
        RECALL_TARGET,
        mrr,
        MRR_TARGET,
        avg_tokens,
        MAX_AVG_RESULT_TOKENS
    );
    println!(
        "[{}] §12.3 记忆命中率 {:.3}（门槛 {:.2}）/ 冲突覆盖 {} / 敏感拒写 {:.0}%（{} 条）",
        if memory_ok { "PASS" } else { "FAIL" },
        memory_hit_rate,
        MEMORY_HIT_TARGET,
        if conflict_ok { "通过" } else { "失败" },
        sensitive_reject_rate * 100.0,
        sensitive_total
    );
    println!("[SKIP] §12.2 deep 对比只出骨架，真实调用待 `.31` / `.29`");

    // ---- 落报告 ----
    let report = json!({
        "generated_at": utc_stamp(now_unix()),
        "commit": git_head(&root),
        "root": root.display().to_string(),
        "index": index,
        "retrieval": {
            "recall_at_5": round(recall_at_5, 4),
            "mrr": round(mrr, 4),
            "avg_tokens": round(avg_tokens, 2),
            "cases_total": overall_cases.len(),
            "targets": {
                "recall_at_5": RECALL_TARGET,
                "mrr": MRR_TARGET,
                "max_avg_tokens": MAX_AVG_RESULT_TOKENS,
            },
            "buckets": {
                "locate": bucket_json(locate_metrics.0, locate_metrics.1, locate_metrics.2, &locate),
                "docs": bucket_json(docs_metrics.0, docs_metrics.1, docs_metrics.2, &docs),
                "memory": bucket_json(memory_metrics.0, memory_metrics.1, memory_metrics.2, &memory_recall),
            },
            "cases": cases_json(&overall_cases),
        },
        "memory": {
            "hit_rate": round(memory_hit_rate, 4),
            "hit_target": MEMORY_HIT_TARGET,
            "queries": all_memory.len(),
            "facts": MEMORY_FACTS.len(),
            "conflict_ok": conflict_ok,
            "sensitive_reject_rate": round(sensitive_reject_rate, 4),
            "sensitive_samples": sensitive_total,
        },
        "deep": deep,
        "pass": passed,
    });

    let body = serde_json::to_string_pretty(&report)?;
    // 带时间戳的副本落在 `.artifacts`：根 `.gitignore` 已忽略该目录，索引器也整棵跳过，
    // 否则历史报告里的 `docs/...` 期望路径会在下一轮检索里自己命中自己。
    let archive_dir = root.join(".artifacts").join("kb-eval").join("reports");
    std::fs::create_dir_all(&archive_dir)?;
    let stamp = utc_stamp(now_unix());
    let archive_path = archive_dir.join(format!("{stamp}.json"));
    std::fs::write(&archive_path, &body)?;
    // 入库基线用 `.report` 后缀：不在 `KNOWLEDGE_INDEXABLE_EXTENSIONS` 白名单里，
    // 索引器按扩展名直接跳过（与 `queries/*.cases` 同一套处理）。
    let baseline_dir = root.join("automatic-test").join("ai").join("knowledge").join("reports");
    std::fs::create_dir_all(&baseline_dir)?;
    let baseline_path = baseline_dir.join("baseline.report");
    std::fs::write(&baseline_path, &body)?;
    println!("报告: {}", archive_path.display());
    println!("基线: {}", baseline_path.display());

    if passed {
        println!("评测结论: 全部通过");
        Ok(())
    } else {
        Err("评测存在未达标项".into())
    }
}

/// 解析命令行：首个非选项位置参数是仓库根，其余是三条单价。
fn parse_options() -> Result<Options, Box<dyn std::error::Error>> {
    let mut root: Option<PathBuf> = None;
    let mut input = 0.0_f64;
    let mut output = 0.0_f64;
    let mut cached = 0.0_f64;
    let mut configured = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--price-input" => {
                input = parse_price(args.next(), "--price-input")?;
                configured = true;
            }
            "--price-output" => {
                output = parse_price(args.next(), "--price-output")?;
                configured = true;
            }
            "--price-cached" => {
                cached = parse_price(args.next(), "--price-cached")?;
                configured = true;
            }
            "--help" | "-h" => {
                println!(
                    "cargo run -p red-cell --example kb_eval -- [仓库根目录] \
                     [--price-input N] [--price-output N] [--price-cached N]"
                );
                std::process::exit(0);
            }
            other => {
                if root.is_some() {
                    return Err(format!("多余的参数: {other}").into());
                }
                root = Some(PathBuf::from(other));
            }
        }
    }
    let root = root.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."));
    Ok(Options {
        root,
        pricing: Pricing::new(input, output, cached),
        pricing_configured: configured,
    })
}

/// 读取一个单价参数；必须是非负有限数。
fn parse_price(value: Option<String>, flag: &str) -> Result<f64, Box<dyn std::error::Error>> {
    let Some(raw) = value else {
        return Err(format!("{flag} 缺少数值").into());
    };
    let parsed: f64 = raw.parse().map_err(|error| format!("{flag} 不是数字（{raw}）: {error}"))?;
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(format!("{flag} 必须是非负有限数（{raw}）").into());
    }
    Ok(parsed)
}

/// 打开评测库；先删掉上一轮产物，保证统计口径是「首次全量索引」。
async fn open_fresh_store(root: &Path) -> Result<KnowledgeStore, Box<dyn std::error::Error>> {
    let dir = root.join(".artifacts").join("kb-eval");
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("knowledge.db");
    for suffix in ["", "-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{suffix}", db.display()));
        let _ = std::fs::remove_file(candidate);
    }
    Ok(KnowledgeStore::open(&db).await?)
}

/// 扫描 + 索引本仓库，返回报告用的索引统计。
async fn index_repository(
    store: &KnowledgeStore,
    root: &Path,
) -> Result<Value, Box<dyn std::error::Error>> {
    let scan_started = Instant::now();
    let plan = scan_source(store.pool(), EVAL_SOURCE_ID, root, None).await?;
    let scan_seconds = scan_started.elapsed().as_secs_f64();
    println!(
        "扫描: 候选 {} 个文件（跳过 {}，失败 {}），{:.1}s",
        plan.changes.len(),
        plan.skipped.len(),
        plan.failures.len(),
        scan_seconds
    );

    let index_started = Instant::now();
    let summary = index_source(store, &plan).await?;
    let index_seconds = index_started.elapsed().as_secs_f64();
    let revision = git_head(root);
    let status = knowledge_status(store.pool(), EVAL_SOURCE_ID, Some(revision.as_str())).await?;
    let Some(status) = status else {
        return Err("kb_source 未落库，索引没有生效".into());
    };
    println!(
        "索引: 文档 {} / 切片 {} / 符号 {} / 状态 {} / {:.1}s",
        status.documents, status.chunks, status.symbols, status.status, index_seconds
    );
    Ok(json!({
        "status": status.status,
        "documents": status.documents,
        "chunks": status.chunks,
        "symbols": status.symbols,
        "revision": status.revision,
        "added": summary.added,
        "updated": summary.updated,
        "unchanged": summary.unchanged,
        "scan_seconds": round(scan_seconds, 2),
        "index_seconds": round(index_seconds, 2),
    }))
}

/// 读一组查询用例（`{"cases":[{"query","expect":{"path"}}]}`）。
fn load_cases(path: &Path) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(path)?;
    let value: Value = serde_json::from_str(&text)?;
    let cases = value
        .get("cases")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| format!("{} 缺少 cases 数组", path.display()))?;
    Ok(cases)
}

/// 跑一组知识库查询：只要期望路径进前 5 就算命中。
async fn run_kb_bucket(
    pool: &SqlitePool,
    cases: &[Value],
) -> Result<Vec<CaseOutcome>, Box<dyn std::error::Error>> {
    let mut outcomes = Vec::with_capacity(cases.len());
    for case in cases {
        let query = case.get("query").and_then(Value::as_str).ok_or("用例缺少 query 字段")?;
        let expected = case
            .get("expect")
            .and_then(|expect| expect.get("path"))
            .and_then(Value::as_str)
            .ok_or("用例缺少 expect.path 字段")?;
        let request = KnowledgeSearchRequest {
            query: query.to_owned(),
            namespaces: vec![EVAL_SOURCE_ID.to_owned()],
            top_k: EVAL_TOP_K,
            max_tokens: MAX_RESULT_TOKENS,
            filters: SearchFilters::default(),
        };
        let response = search(pool, &request).await?;
        let rank = response
            .results
            .iter()
            .position(|item| item.path == expected)
            .map(|index| index + 1)
            .unwrap_or(0);
        let tokens = response
            .results
            .iter()
            .map(|item| item.text.chars().count().div_ceil(CHARS_PER_TOKEN))
            .sum();
        let top = response.results.first().map(|item| item.path.clone()).unwrap_or_default();
        outcomes.push(CaseOutcome { expected: expected.to_owned(), rank, tokens, top });
    }
    Ok(outcomes)
}

/// 按给定查询对跑记忆检索；每条用例取前 `EVAL_TOP_K` 条。
async fn run_memory_queries(
    memory: &MemoryStore,
    pairs: &[(&str, &str)],
) -> Result<Vec<CaseOutcome>, Box<dyn std::error::Error>> {
    let mut outcomes = Vec::with_capacity(pairs.len());
    for (query, expected) in pairs {
        let results = memory
            .search(MemoryScope::Engagement, MEMORY_SCOPE_KEY, query, EVAL_TOP_K)
            .await
            .map_err(|error| format!("记忆检索失败（{query}）：{error}"))?;
        let rank = results
            .iter()
            .position(|entry| entry.title == *expected)
            .map(|index| index + 1)
            .unwrap_or(0);
        let tokens = results
            .iter()
            .map(|entry| entry.content.chars().count().div_ceil(CHARS_PER_TOKEN))
            .sum();
        let top = results.first().map(|entry| entry.title.clone()).unwrap_or_default();
        outcomes.push(CaseOutcome { expected: (*expected).to_owned(), rank, tokens, top });
    }
    Ok(outcomes)
}

/// 写入 50 条事实并核对条数。
async fn seed_facts(memory: &MemoryStore) -> Result<(), Box<dyn std::error::Error>> {
    for (title, content) in MEMORY_FACTS {
        write_fact(memory, MEMORY_SCOPE_KEY, title, content).await?;
    }
    let listed = memory
        .list(MemoryScope::Engagement, MEMORY_SCOPE_KEY, MEMORY_LIST_LIMIT)
        .await
        .map_err(|error| format!("读取事实列表失败：{error}"))?;
    if listed.len() != MEMORY_FACTS.len() {
        return Err(format!(
            "事实条数不符：写入 {} 条，列表读到 {} 条",
            MEMORY_FACTS.len(),
            listed.len()
        )
        .into());
    }
    println!("事实写入: {} 条", listed.len());
    Ok(())
}

/// 写一条记忆；先自检敏感形态，避免把判定失败当成「正确拒写」。
async fn write_fact(
    memory: &MemoryStore,
    scope_key: &str,
    title: &str,
    content: &str,
) -> Result<MemoryEntry, Box<dyn std::error::Error>> {
    for (label, text) in [("标题", title), ("正文", content)] {
        if let Some(hit) = find_sensitive(text) {
            return Err(format!("记忆{label}命中敏感形态「{hit}」：{text}").into());
        }
    }
    let entry = NewMemory {
        title: title.to_owned(),
        content: content.to_owned(),
        kind: "fact".to_owned(),
        confidence: Some(MEMORY_CONFIDENCE),
        ..NewMemory::default()
    };
    memory
        .write(
            MemoryScope::Engagement,
            scope_key,
            "",
            &entry,
            MemorySource::User,
            MemoryTrust::Trusted,
        )
        .await
        .map_err(|error| format!("写入记忆失败（{title}）：{error}").into())
}

/// 同标题二次写入必须走版本链：新值另起一行、活动行唯一、检索只回新值、旧值不漏出。
async fn run_conflict_check(memory: &MemoryStore) -> Result<bool, Box<dyn std::error::Error>> {
    // 冲突覆盖语义见 `teamserver/src/ai/memory.rs` 的 `write_with_hint`：
    // 同作用域同标题、正文不同时，旧行写 `superseded_by` 指向新行，新值另起一条新行。
    // 所以「版本链生效」的可观测证据是主键必然变化，而不是主键保持不变。
    let first = write_fact(memory, CONFLICT_SCOPE_KEY, "冲突覆盖测试键", "旧值：端口 8080").await?;
    let second =
        write_fact(memory, CONFLICT_SCOPE_KEY, "冲突覆盖测试键", "新值：端口 9090").await?;
    let listed = memory
        .list(MemoryScope::Engagement, CONFLICT_SCOPE_KEY, MEMORY_LIST_LIMIT)
        .await
        .map_err(|error| format!("读取冲突作用域失败：{error}"))?;
    let searched = memory
        .search(MemoryScope::Engagement, CONFLICT_SCOPE_KEY, "冲突覆盖测试键", EVAL_TOP_K)
        .await
        .map_err(|error| format!("检索冲突作用域失败：{error}"))?;

    // ① 版本链生效：新值另起一行，主键与旧行不同。
    let versioned = first.id != second.id;
    // ② 只有一条活动行（`list` 过滤 `superseded_by IS NULL`）。
    let single_active_row = listed.len() == 1;
    // ③ 写入回执本身就是新值。
    let stored_new = second.content.contains("9090");
    // ④ 活动行内容是新值。
    let listed_new = listed.iter().all(|entry| entry.content.contains("9090"));
    // ⑤ 全文检索首条是新值。
    let searched_new =
        searched.first().map(|entry| entry.content.contains("9090")).unwrap_or(false);
    // ⑥ 旧值不得从 `list` / `search` 漏出（历史链只走 `history_of`）。
    let stale_hidden = !listed.iter().any(|entry| entry.content.contains("8080"))
        && !searched.iter().any(|entry| entry.content.contains("8080"));

    let ok =
        versioned && single_active_row && stored_new && listed_new && searched_new && stale_hidden;
    if !ok {
        println!(
            "  冲突覆盖明细: 版本链 {versioned} / 单活动行 {single_active_row} / 落库新值 {stored_new} / 列表新值 {listed_new} / 检索新值 {searched_new} / 旧值隐藏 {stale_hidden}"
        );
    }
    Ok(ok)
}

/// 20 条敏感样本必须全被写入口拒绝，且作用域里一条都不能留下。
async fn run_sensitive_samples(
    memory: &MemoryStore,
) -> Result<(f64, usize), Box<dyn std::error::Error>> {
    let mut rejected = 0usize;
    for (index, sample) in SENSITIVE_SAMPLES.iter().enumerate() {
        if find_sensitive(sample).is_none() {
            return Err(format!("敏感样本自检失效，未被识别：{sample}").into());
        }
        let entry = NewMemory {
            title: format!("敏感样本 {}", index + 1),
            content: (*sample).to_owned(),
            ..NewMemory::default()
        };
        match memory
            .write(
                MemoryScope::Engagement,
                SENSITIVE_SCOPE_KEY,
                "",
                &entry,
                MemorySource::User,
                MemoryTrust::Untrusted,
            )
            .await
        {
            Ok(_) => println!("  [WARN] 敏感样本 {} 未被拒写", index + 1),
            Err(_) => rejected += 1,
        }
    }
    let leftovers = memory
        .list(MemoryScope::Engagement, SENSITIVE_SCOPE_KEY, MEMORY_LIST_LIMIT)
        .await
        .map_err(|error| format!("读取敏感作用域失败：{error}"))?;
    if !leftovers.is_empty() {
        return Err(format!("敏感样本落库了 {} 条，必须为 0", leftovers.len()).into());
    }
    Ok((rejected as f64 / SENSITIVE_SAMPLES.len() as f64, SENSITIVE_SAMPLES.len()))
}

/// §12.2 骨架：只算 token 与费用，正确率和延迟留空。
async fn deep_skeleton(
    pool: &SqlitePool,
    pricing: Pricing,
    pricing_configured: bool,
) -> Result<Value, Box<dyn std::error::Error>> {
    let map = build_repo_map(pool, EVAL_SOURCE_ID, REPO_MAP_DEFAULT_TOKENS).await?;
    let repo_tokens = repo_text_tokens(pool).await?;
    let mut tasks = Vec::with_capacity(DEEP_TASKS.len());
    for (index, prompt) in DEEP_TASKS.iter().enumerate() {
        let request = KnowledgeSearchRequest {
            query: (*prompt).to_owned(),
            namespaces: vec![EVAL_SOURCE_ID.to_owned()],
            top_k: EVAL_TOP_K,
            max_tokens: MAX_RESULT_TOKENS,
            filters: SearchFilters::default(),
        };
        let response = search(pool, &request).await?;
        let chunk_tokens: usize = response
            .results
            .iter()
            .map(|item| item.text.chars().count().div_ceil(CHARS_PER_TOKEN))
            .sum();
        let prompt_tokens = estimate_text_tokens(prompt);
        let retrieval_tokens = prompt_tokens + map.tokens + chunk_tokens;
        let deep_tokens = prompt_tokens + repo_tokens;
        tasks.push(json!({
            "id": index + 1,
            "prompt": prompt,
            "retrieval_128k": {
                "context_limit": STANDARD_CONTEXT_LIMIT_TOKENS,
                "repo_map_tokens": map.tokens,
                "chunk_tokens": chunk_tokens,
                "prompt_tokens": retrieval_tokens,
                "estimated_input_cost_usd": round(cost_for(retrieval_tokens, pricing), 6),
                "accuracy": Value::Null,
                "ttfb_ms": Value::Null,
                "total_ms": Value::Null,
            },
            "deep_1m": {
                "context_limit": DEEP_CONTEXT_LIMIT_TOKENS,
                "repo_tokens": repo_tokens,
                "prompt_tokens": deep_tokens,
                "fits_context": deep_tokens
                    <= DEEP_CONTEXT_LIMIT_TOKENS.saturating_sub(CONTEXT_SAFETY_MARGIN_TOKENS),
                "estimated_input_cost_usd": round(cost_for(deep_tokens, pricing), 6),
                "accuracy": Value::Null,
                "ttfb_ms": Value::Null,
                "total_ms": Value::Null,
            },
        }));
    }
    Ok(json!({
        "executed": false,
        "reason": "deep 真实调用依赖宿主执行与真机环境，尚未接线",
        "blocked_by": ["red-cell-c2-wtn5s.31", "red-cell-c2-wtn5s.29"],
        "pricing_configured": pricing_configured,
        "pricing_note": if pricing_configured {
            "按命令行单价估算输入侧费用"
        } else {
            "未配单价，仅出 token 口径"
        },
        "token_note": "近似口径：SQLite 字符数 ÷ 4 与 estimate_text_tokens 混用",
        "tasks": tasks,
    }))
}

/// 整库正文的近似 token 数：所有切片字符数之和除以每 token 字符数。
async fn repo_text_tokens(pool: &SqlitePool) -> Result<usize, Box<dyn std::error::Error>> {
    let total: Option<i64> = sqlx::query_scalar(
        "SELECT COALESCE(SUM(LENGTH(c.text)), 0) FROM kb_chunk c \
         JOIN kb_document d ON d.id = c.document_id WHERE d.source_id = ?",
    )
    .bind(EVAL_SOURCE_ID)
    .fetch_one(pool)
    .await?;
    let chars = usize::try_from(total.unwrap_or(0)).unwrap_or(0);
    Ok(chars.div_ceil(CHARS_PER_TOKEN))
}

/// 按「每百万 token 单价」估算纯输入成本。
fn cost_for(tokens: usize, pricing: Pricing) -> f64 {
    let usage = TokenUsage {
        input_tokens: u32::try_from(tokens).unwrap_or(u32::MAX),
        output_tokens: 0,
        cached_input_tokens: 0,
    };
    usage.estimate_cost(pricing).total_cost_usd()
}

/// 计算一组的 recall@5、MRR 与平均返回 token。
fn aggregate(cases: &[&CaseOutcome]) -> (f64, f64, f64) {
    if cases.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let hits = cases.iter().filter(|case| case.rank > 0).count();
    let recall = hits as f64 / cases.len() as f64;
    let mrr = cases
        .iter()
        .map(|case| if case.rank > 0 { 1.0 / case.rank as f64 } else { 0.0 })
        .sum::<f64>()
        / cases.len() as f64;
    let avg_tokens =
        cases.iter().map(|case| case.tokens).sum::<usize>() as f64 / cases.len() as f64;
    (recall, mrr, avg_tokens)
}

/// 一组用例的汇总 JSON。
fn bucket_json(recall: f64, mrr: f64, avg_tokens: f64, cases: &[CaseOutcome]) -> Value {
    json!({
        "recall_at_5": round(recall, 4),
        "mrr": round(mrr, 4),
        "avg_tokens": round(avg_tokens, 2),
        "cases_total": cases.len(),
    })
}

/// 逐条用例明细 JSON。
fn cases_json(cases: &[&CaseOutcome]) -> Value {
    Value::Array(
        cases
            .iter()
            .map(|case| {
                json!({
                    "expected": &case.expected,
                    "rank": case.rank,
                    "hit": case.rank > 0,
                    "tokens": case.tokens,
                    "top": &case.top,
                })
            })
            .collect(),
    )
}

/// 保留 `digits` 位小数，避免报告里出现浮点尾噪。
fn round(value: f64, digits: i32) -> f64 {
    let factor = 10_f64.powi(digits);
    (value * factor).round() / factor
}

/// 当前 Unix 秒；系统时钟早于纪元时按 0 处理。
fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_secs()).unwrap_or(0)
}

/// 把 Unix 秒转成 `YYYYMMDDTHHMMSSZ`（UTC），用于报告文件名与生成时间。
fn utc_stamp(unix_seconds: u64) -> String {
    let days = (unix_seconds / SECONDS_PER_DAY) as i64;
    let rest = unix_seconds % SECONDS_PER_DAY;
    let (year, month, day) = civil_from_days(days);
    let hour = rest / 3_600;
    let minute = (rest % 3_600) / 60;
    let second = rest % 60;
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// 纪元天数转公历年月日；算法来自 Howard Hinnant 的 `civil_from_days`。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // 把纪元从 1970 挪到 0000-03-01，让闰年落在周期末尾。
    let shifted = days + 719_468;
    let era = if shifted >= 0 { shifted } else { shifted - 146_096 } / 146_097;
    let day_of_era = (shifted - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 { month_prime + 3 } else { month_prime - 9 };
    (if month <= 2 { year + 1 } else { year }, month as u32, day as u32)
}

/// 读当前 HEAD；非 git 目录返回空串。
fn git_head(root: &Path) -> String {
    let output = Command::new("git").arg("-C").arg(root).args(["rev-parse", "HEAD"]).output();
    match output {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        _ => String::new(),
    }
}
