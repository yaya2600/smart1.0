//! 轻量级符号提取：给 `kb_symbol` 与 repo map 提供「名字 + 起止行」。
//!
//! 为什么不用 tree-sitter：本仓库的依赖策略不允许为索引功能新引一棵 C 依赖
//! 树，而符号表只需要三个字段（名字、种类、起止行）。这里用逐行前缀匹配 +
//! 括号配平做近似，精度足够支撑「按符号定位文件:行号」与 repo map 排序。
//!
//! 已知局限（都按“宁可少报，不阻断开跑”处理）：
//! 1. 多行签名按括号配平取结束行，名字取关键字后的第一个标识符；
//! 2. 字符串与行内注释会被清理掉再数括号，但多行原始字符串（Rust `r#"`）未特判；
//! 3. 宏生成 / 泛型嵌套 / `impl Trait for Type` 的复杂形式只保证不 panic，
//!    名字可能退化成路径前缀；
//! 4. 单引号不当作字符串定界符（Rust 生命周期 `&'a str` 太常见），
//!    TypeScript 里 `'{'` 这种写法可能让结束行偏大。

use std::collections::BTreeSet;

/// 符号名长度上限；超过视为误判（例如整行代码被当成名字）直接丢弃。
pub const SYMBOL_MAX_NAME_CHARS: usize = 96;
/// 声明行之后继续寻找 `{` 的最大行数，覆盖 Rust/TS 常见的多行签名。
pub const SYMBOL_BRACE_LOOKAHEAD_LINES: usize = 8;
/// 文件无块结构（单行声明）时的跨度：只占声明这一行。
pub const SYMBOL_SINGLE_LINE_SPAN: usize = 1;

/// 符号种类；落库为小写字符串，供检索与 repo map 展示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SymbolKind {
    /// 函数或方法（Rust `fn`、TS `function`、Go `func`、Python `def`）。
    Function,
    /// 结构体（Rust `struct`、Go `type X struct`）。
    Struct,
    /// 枚举（Rust `enum`、TS `enum`）。
    Enum,
    /// trait（Rust）。
    Trait,
    /// impl 块；名字取被实现的类型，便于“谁实现了这个 trait”的定位。
    Impl,
    /// 模块（Rust `mod`）。
    Module,
    /// 类（TS/JS/Python `class`）。
    Class,
    /// 接口（TS `interface`、Go `type X interface`）。
    Interface,
    /// 类型别名（Rust `type`、TS `type`、Go 其它 `type`）。
    TypeAlias,
    /// 常量或静态量（Rust `const`/`static`、TS `const`）。
    Constant,
    /// 文档标题（Markdown `#`），按层级嵌套。
    Heading,
}

impl SymbolKind {
    /// 落库用的稳定小写标识；改值等于改 schema 语义，需要迁移。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Impl => "impl",
            Self::Module => "module",
            Self::Class => "class",
            Self::Interface => "interface",
            Self::TypeAlias => "type",
            Self::Constant => "constant",
            Self::Heading => "heading",
        }
    }
}

/// 一个符号；行号 1 起算、闭区间。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    /// 符号名；impl 块取目标类型名。
    pub name: String,
    /// 符号种类。
    pub kind: SymbolKind,
    /// 起始行（含）。
    pub start_line: usize,
    /// 结束行（含）；至少等于起始行。
    pub end_line: usize,
}

impl Symbol {
    /// 覆盖行数；用于挑选“最内层符号”。
    pub fn span(&self) -> usize {
        self.end_line.saturating_sub(self.start_line) + 1
    }
}

/// 从文件正文提取符号；`lang` 取值与 [`super::index`] 的 `language_of` 一致。
///
/// 返回按起始行升序排列、同起点同名的重复项已去重的列表。
pub fn extract_symbols(text: &str, lang: Option<&str>) -> Vec<Symbol> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    if is_markdown(lang) {
        return extract_markdown_headings(&lines);
    }
    let python = is_python(lang);
    let mut seen: BTreeSet<(usize, String)> = BTreeSet::new();
    let mut symbols = Vec::new();
    let mut block_comment = false;
    for (index, raw) in lines.iter().enumerate() {
        // 逐行清理字符串与注释后再判断声明，避免把注释里的 “fn xxx” 入库。
        let cleaned = strip_literals_and_comments(raw, &mut block_comment);
        let trimmed = cleaned.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let matched =
            if python { python_declaration(trimmed) } else { generic_declaration(trimmed) };
        let Some((kind, name)) = matched else { continue };
        if name.chars().count() > SYMBOL_MAX_NAME_CHARS {
            continue;
        }
        if !seen.insert((index, name.clone())) {
            continue;
        }
        let end_line = if python {
            python_block_end(&lines, index)
        } else {
            brace_block_end(&lines, index).unwrap_or(index + SYMBOL_SINGLE_LINE_SPAN)
        };
        symbols.push(Symbol {
            name,
            kind,
            start_line: index + 1,
            end_line: end_line.max(index + 1),
        });
    }
    symbols
}

/// 找出覆盖指定行的最内层符号名；没有则返回 `None`。
///
/// “最内层”= 跨度最小：方法优先于 impl 块，逗号函数优先于外层模块。
pub fn enclosing_symbol(symbols: &[Symbol], line: usize) -> Option<&str> {
    symbols
        .iter()
        .filter(|symbol| symbol.start_line <= line && line <= symbol.end_line)
        .min_by_key(|symbol| symbol.span())
        .map(|symbol| symbol.name.as_str())
}

/// Markdown 判定：`language_of` 对 `.md` 返回 `markdown`。
fn is_markdown(lang: Option<&str>) -> bool {
    matches!(lang, Some("markdown" | "md"))
}

/// Python 判定：缩进决定块边界，不能走括号规则。
fn is_python(lang: Option<&str>) -> bool {
    matches!(lang, Some("python" | "py"))
}

/// 行首缩进的空格数；Tab 按 4 空格计，用于 Python 块边界比较。
fn indent_width(line: &str) -> usize {
    let mut width = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => width += 1,
            '\t' => width += 4,
            _ => break,
        }
    }
    width
}

/// 把字符串内容与注释替换成空格，只保留结构字符（括号、关键字）。
///
/// 这样 `let text = "{";` 里的 `{` 不会打乱括号配平；`// fn fake` 也不会
/// 被当成声明。`block_comment` 跨行传递。
fn strip_literals_and_comments(line: &str, block_comment: &mut bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if *block_comment {
            if ch == '*' && chars.peek() == Some(&'/') {
                chars.next();
                *block_comment = false;
            }
            out.push(' ');
            continue;
        }
        if let Some(delimiter) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == delimiter {
                quote = None;
            }
            out.push(' ');
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'/') {
            break;
        }
        if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            *block_comment = true;
            out.push(' ');
            continue;
        }
        if ch == '"' || ch == '`' {
            quote = Some(ch);
            out.push(' ');
            continue;
        }
        out.push(ch);
    }
    out
}

/// 括号配平求结束行；找不到 `{` 时返回 `None`（交给单行兜底）。
fn brace_block_end(lines: &[&str], start: usize) -> Option<usize> {
    let mut block_comment = false;
    let mut depth = 0i32;
    let mut opened = false;
    let lookahead = (start + SYMBOL_BRACE_LOOKAHEAD_LINES).min(lines.len());
    for (offset, raw) in lines[start..lookahead].iter().enumerate() {
        let cleaned = strip_literals_and_comments(raw, &mut block_comment);
        for ch in cleaned.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if opened && depth <= 0 {
            return Some(start + offset + 1);
        }
    }
    if !opened {
        return None;
    }
    for (index, raw) in lines.iter().enumerate().skip(lookahead) {
        let cleaned = strip_literals_and_comments(raw, &mut block_comment);
        for ch in cleaned.chars() {
            match ch {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 {
            return Some(index + 1);
        }
    }
    // 括号没闭合（文件被截断 / 语法错误）：算到文件尾，宁可偏大。
    Some(lines.len())
}

/// Python 缩进块：后续非空行缩进 <= 声明行缩进即结束。
fn python_block_end(lines: &[&str], start: usize) -> usize {
    let base = indent_width(lines[start]);
    let mut end = start + 1;
    for (index, raw) in lines.iter().enumerate().skip(start + 1) {
        if raw.trim().is_empty() {
            continue;
        }
        if indent_width(raw) <= base {
            break;
        }
        end = index + 1;
    }
    end.max(start + 1)
}

/// Python 声明：`def` / `async def` / `class`。
fn python_declaration(line: &str) -> Option<(SymbolKind, String)> {
    let tokens: Vec<&str> = line.split_whitespace().take(4).collect();
    for (index, token) in tokens.iter().enumerate() {
        match *token {
            "def" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Function, name));
            }
            "class" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Class, name));
            }
            // async def：跳过 async，下一轮命中 def。
            "async" | "@" => {}
            _ => {}
        }
    }
    None
}

/// 通用声明（Rust / TS / JS / Go / 未知语言）。
///
/// 只在行首前 8 个 token 里找关键字，避免把表达式里的 `class` 之类误判。
fn generic_declaration(line: &str) -> Option<(SymbolKind, String)> {
    let tokens: Vec<&str> = line.split_whitespace().take(8).collect();
    let mut index = 0usize;
    while index < tokens.len() {
        let token = tokens[index];
        match token {
            "fn" | "function" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Function, name));
            }
            "func" => {
                // Go 方法：`func (s *Server) Handle(...)`，名字在接收者右括号之后。
                if tokens.get(index + 1).is_some_and(|next| next.starts_with('(')) {
                    let mut cursor = index + 1;
                    while cursor < tokens.len() && !tokens[cursor].contains(')') {
                        cursor += 1;
                    }
                    return tokens
                        .get(cursor + 1)
                        .and_then(|item| clean_ident(item))
                        .map(|name| (SymbolKind::Function, name));
                }
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Function, name));
            }
            "struct" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Struct, name));
            }
            "enum" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Enum, name));
            }
            "trait" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Trait, name));
            }
            "class" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Class, name));
            }
            "interface" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Interface, name));
            }
            "mod" => {
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Module, name));
            }
            "impl" => {
                // `impl Foo` / `impl<T> Bar<T>` / `impl Trait for Foo`：优先取 for 之后。
                let rest = &tokens[(index + 1).min(tokens.len())..];
                let target = rest.iter().position(|item| *item == "for").map(|found| found + 1);
                return rest
                    .get(target.unwrap_or(0))
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Impl, name));
            }
            "type" => {
                let name = tokens.get(index + 1).and_then(|item| clean_ident(item))?;
                let kind = match tokens.get(index + 2).copied() {
                    Some("struct") => SymbolKind::Struct,
                    Some("interface") => SymbolKind::Interface,
                    _ => SymbolKind::TypeAlias,
                };
                return Some((kind, name));
            }
            "const" | "static" => {
                // `const fn` 是函数：跳过 const，让下一轮命中 fn。
                if tokens.get(index + 1) == Some(&"fn") {
                    index += 1;
                    continue;
                }
                return tokens
                    .get(index + 1)
                    .and_then(|item| clean_ident(item))
                    .map(|name| (SymbolKind::Constant, name));
            }
            _ => {}
        }
        // `impl<T>` 与关键字黏在同一个 token 时也要识别。
        if token.starts_with("impl") && token.len() > 4 {
            let rest = &tokens[(index + 1).min(tokens.len())..];
            let target = rest.iter().position(|item| *item == "for").map(|found| found + 1);
            return rest
                .get(target.unwrap_or(0))
                .and_then(|item| clean_ident(item))
                .map(|name| (SymbolKind::Impl, name));
        }
        index += 1;
    }
    None
}

/// 标识符清洗：保留字母数字、下划线、`$`、`:`、`#`，遇到其它字符截断。
///
/// 保留 `:` 是为了 `crate::foo::Bar` 这类路径名；`Foo<T>` 会在 `<` 处截断，
/// 得到 `Foo`。纯符号（`->`、`{`）返回 `None`。
fn clean_ident(token: &str) -> Option<String> {
    let name: String = token
        .chars()
        .take_while(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$' | ':' | '#'))
        .collect();
    let name = name.trim_end_matches(':').trim_start_matches('#');
    if name.is_empty() { None } else { Some(name.to_string()) }
}

/// Markdown 标题：按 `#` 层级嵌套，父标题止于下一个同级或更高级标题。
fn extract_markdown_headings(lines: &[&str]) -> Vec<Symbol> {
    /// 标题候选：行下标（0 起）、层级、名字。
    struct Heading {
        line: usize,
        level: usize,
        name: String,
    }
    let mut headings: Vec<Heading> = Vec::new();
    let mut in_fence = false;
    for (index, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim_start();
        // 代码围栏内的 `#` 不是标题（`# comment` 在 shell 片段里很常见）。
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some((level, name)) = parse_heading(trimmed) {
            headings.push(Heading { line: index, level, name });
        }
    }
    let capacity = headings.len();
    let mut symbols = Vec::with_capacity(capacity);
    for (position, heading) in headings.iter().enumerate() {
        let end = headings[position + 1..]
            .iter()
            .find(|next| next.level <= heading.level)
            .map(|next| next.line)
            .unwrap_or(lines.len());
        symbols.push(Symbol {
            name: heading.name.clone(),
            kind: SymbolKind::Heading,
            start_line: heading.line + 1,
            end_line: end.max(heading.line + 1),
        });
    }
    symbols
}

/// 解析 `### 标题`；返回（层级、名字）。
fn parse_heading(line: &str) -> Option<(usize, String)> {
    let level = line.chars().take_while(|ch| *ch == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = line[level..].trim();
    if rest.is_empty() {
        return None;
    }
    let name = rest.trim_end_matches('#').trim();
    if name.is_empty() { None } else { Some((level, name.to_string())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rust：pub/async 修饰、多行签名、impl 块取目标类型。
    #[test]
    fn rust_symbols_cover_functions_and_impls() {
        let text = r#"
pub struct Store { pool: u8 }

impl Store {
    pub async fn open(path: &str) -> Self {
        let text = "{";
        Store { pool: 1 }
    }
}

pub(crate) const LIMIT: usize = 8;
pub trait Codec {}
"#;
        let symbols = extract_symbols(text, Some("rust"));
        let names: Vec<(&str, &str)> =
            symbols.iter().map(|item| (item.name.as_str(), item.kind.as_str())).collect();
        assert!(names.contains(&("Store", "struct")));
        assert!(names.contains(&("Store", "impl")));
        assert!(names.contains(&("open", "function")));
        assert!(names.contains(&("LIMIT", "constant")));
        assert!(names.contains(&("Codec", "trait")));
        let open = symbols.iter().find(|item| item.name == "open").expect("open");
        // 字符串里的 `{` 不能把结束行带偏：方法结束于第 9 行。
        assert_eq!(open.start_line, 5);
        assert_eq!(open.end_line, 8);
    }

    /// Python：缩进块边界，`async def` 与装饰器都能识别。
    #[test]
    fn python_blocks_follow_indentation() {
        let text = "import os\n\nclass Runner:\n    def start(self):\n        if True:\n            return 1\n\n    async def stop(self):\n        pass\n";
        let symbols = extract_symbols(text, Some("python"));
        let start = symbols.iter().find(|item| item.name == "start").expect("start");
        assert_eq!(start.kind, SymbolKind::Function);
        assert_eq!(start.start_line, 4);
        assert_eq!(start.end_line, 6);
        let stop = symbols.iter().find(|item| item.name == "stop").expect("stop");
        assert_eq!(stop.end_line, 9);
        let class = symbols.iter().find(|item| item.name == "Runner").expect("Runner");
        assert_eq!(class.end_line, 9);
    }

    /// TypeScript 与 Go：export/interface/type，Go 方法与 type 结构。
    #[test]
    fn typescript_and_go_declarations() {
        let ts = "export interface Config { id: string }\nexport class Server {\n  handle() {}\n}\nexport type Id = string;\n";
        let names: Vec<String> =
            extract_symbols(ts, Some("typescript")).into_iter().map(|item| item.name).collect();
        assert_eq!(names, vec!["Config", "Server", "Id"]);

        let go = "package main\n\ntype Server struct {\n\tid int\n}\n\nfunc (s *Server) Handle() {\n}\n\nfunc main() {}\n";
        let symbols = extract_symbols(go, Some("go"));
        let names: Vec<(&str, &str)> =
            symbols.iter().map(|item| (item.name.as_str(), item.kind.as_str())).collect();
        assert!(names.contains(&("Server", "struct")));
        assert!(names.contains(&("Handle", "function")));
        assert!(names.contains(&("main", "function")));
    }

    /// Markdown：标题按层级嵌套，代码围栏里的 `#` 不算标题。
    #[test]
    fn markdown_headings_nest_by_level() {
        let text = "# 顶层\n\n正文\n\n```sh\n# 不是标题\n```\n\n## 子节\n\n正文\n\n# 第二顶层\n";
        let symbols = extract_symbols(text, Some("markdown"));
        let names: Vec<&str> = symbols.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, vec!["顶层", "子节", "第二顶层"]);
        assert_eq!(symbols[0].start_line, 1);
        assert_eq!(symbols[0].end_line, 12);
        assert_eq!(symbols[1].end_line, 12);
    }

    /// 注释里的声明不入库；包含关系按最内层符号取值。
    #[test]
    fn comments_are_ignored_and_enclosing_prefers_innermost() {
        let text = "// fn fake() {}\nfn real() {\n    // fn inner_fake() {}\n}\n";
        let symbols = extract_symbols(text, Some("rust"));
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "real");
        assert_eq!(enclosing_symbol(&symbols, 2), Some("real"));
        assert_eq!(enclosing_symbol(&symbols, 99), None);

        let nested = vec![
            Symbol { name: "outer".into(), kind: SymbolKind::Impl, start_line: 1, end_line: 10 },
            Symbol { name: "inner".into(), kind: SymbolKind::Function, start_line: 3, end_line: 5 },
        ];
        assert_eq!(enclosing_symbol(&nested, 4), Some("inner"));
        assert_eq!(enclosing_symbol(&nested, 8), Some("outer"));
    }
}
