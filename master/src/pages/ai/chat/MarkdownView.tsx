//! 助手正文的 Markdown 渲染。
//!
//! 只负责「把一段文本画成可读的富文本」，不碰任何业务状态。
//! 组件映射集中在文件末尾，颜色全部取 index.css 的语义 token，
//! 不引入 @tailwindcss/typography（Tailwind v4 下没有 prose 类）。
//!
//! 流式期间如果代码围栏还没闭合，会临时补一个结束围栏，
//! 否则整段回答会在流式过程中被吃成一个巨大的代码块，读完再跳回正文。

import {
  isValidElement,
  memo,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactElement,
  type ReactNode,
} from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { Check, Copy, CornerDownLeft } from "lucide-react";
import { appendAiChatInput } from "../../../lib/aiChatStore";
import { writeClipboardText } from "../../../lib/clipboard";
import { safeMarkdownImageSrc, safeMarkdownLinkHref } from "./markdownUrls";
import { Button } from "../../../components/ui/button";
import { COLLAPSED_MAX_HEIGHT, shouldCollapse } from "./collapse";
import { focusAiComposer } from "./composerFocus";

/** 常见语言的显示名；未收录的按原样显示，不做猜测。 */
const LANGUAGE_LABEL: Record<string, string> = {
  js: "JavaScript",
  jsx: "JSX",
  ts: "TypeScript",
  tsx: "TSX",
  py: "Python",
  rs: "Rust",
  go: "Go",
  java: "Java",
  c: "C",
  cpp: "C++",
  cs: "C#",
  sh: "Shell",
  bash: "Shell",
  ps1: "PowerShell",
  sql: "SQL",
  json: "JSON",
  yaml: "YAML",
  yml: "YAML",
  toml: "TOML",
  html: "HTML",
  css: "CSS",
  diff: "Diff",
  text: "纯文本",
};

/** 复制成功后回显勾选的时长：够看清，又不会长期占位。 */
const COPIED_FEEDBACK_MS = 1200;

/** 判断流式文本里的代码围栏是否成对；奇数说明结尾围栏还没吐出来。 */
function hasOpenFence(text: string): boolean {
  // 只数行首三反引号，正文里出现的 ``` 不算围栏。
  const fences = text.match(/^```/gm);
  return fences !== null && fences.length % 2 === 1;
}

/** 代码块的顶部工具条：语言名 + 插入 / 复制按钮。 */
function CodeBlockHeader(props: { language: string; code: string }) {
  const [copied, setCopied] = useState(false);
  // 组件卸载后不再写状态，避免流式重渲染期间出现无主 setState。
  const timerRef = useRef<number | null>(null);
  useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  // 把整段代码追加到输入框：用户常要把示例改成自己的参数再执行。
  const handleInsert = () => {
    appendAiChatInput(props.code);
    focusAiComposer();
  };

  const handleCopy = async () => {
    const ok = await writeClipboardText(props.code);
    if (!ok) return;
    setCopied(true);
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => setCopied(false), COPIED_FEEDBACK_MS);
  };

  return (
    <div className="flex items-center gap-2 border-b border-line bg-surface-3 px-2.5 py-1">
      <span className="min-w-0 flex-1 truncate font-mono text-[11px] uppercase tracking-wide text-text-3">
        {LANGUAGE_LABEL[props.language] ?? props.language ?? "代码"}
      </span>
      <button
        type="button"
        onClick={() => void handleCopy()}
        className="inline-flex h-7 items-center gap-1 rounded-sm px-2 text-[11px] text-text-3 transition-colors hover:bg-surface-2 hover:text-text focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        aria-label={copied ? "已复制代码" : "复制代码"}
      >
        {copied ? (
          <Check className="size-3" aria-hidden="true" />
        ) : (
          <Copy className="size-3" aria-hidden="true" />
        )}
        {copied ? "已复制" : "复制"}
      </button>
      <button
        type="button"
        onClick={handleInsert}
        title="插入到输入框"
        className="inline-flex h-7 items-center gap-1 rounded-sm px-2 text-[11px] text-text-3 transition-colors hover:bg-surface-2 hover:text-text focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        aria-label="插入到输入框"
      >
        <CornerDownLeft className="size-3" aria-hidden="true" />
        插入
      </button>
    </div>
  );
}

/** 独立代码块：自带横向滚动与纵向上限，长输出不会把整页撑爆。 */
function CodeBlock(props: { language: string; code: string }) {
  return (
    <div className="mt-2 overflow-hidden rounded-sm border border-line bg-surface-2">
      <CodeBlockHeader language={props.language} code={props.code} />
      <pre className="max-h-[420px] overflow-auto p-2.5 font-mono text-[12px] leading-relaxed text-text-2">
        <code>{props.code}</code>
      </pre>
    </div>
  );
}

/** 从 `<pre>` 的子节点里取出语言与源码；结构异常时返回 null 交给兜底路径。 */
function readCodeFence(children: ReactNode): { language: string; code: string } | null {
  if (!isValidElement(children)) return null;
  const element = children as ReactElement<{ className?: string; children?: ReactNode }>;
  const className = element.props.className ?? "";
  const language = /language-([\w+#-]+)/.exec(className)?.[1] ?? "";
  // 代码末尾的换行来自围栏语法，不属于内容本身。
  const code = String(element.props.children ?? "").replace(/\n$/, "");
  return { language, code };
}

/** 组件映射：所有块级元素统一走 mt-2，容器再用 first:mt-0 抵消首行间距。 */
const COMPONENTS: Components = {
  // 代码块在外层 pre 一次处理完，这里只处理行内代码。
  pre: ({ children }) => {
    const fence = readCodeFence(children);
    if (fence === null) {
      return <pre className="mt-2 overflow-auto font-mono text-[12px]">{children}</pre>;
    }
    return <CodeBlock language={fence.language} code={fence.code} />;
  },
  code: ({ children }) => (
    <code className="rounded bg-surface-3 px-[5px] py-px font-mono text-[12px] text-text">{children}</code>
  ),
  p: ({ children }) => <p className="mt-2 whitespace-pre-wrap break-words first:mt-0">{children}</p>,
  a: ({ href, children }) => {
    const safeHref = safeMarkdownLinkHref(href);
    if (!safeHref) {
      // 协议不在白名单（如 file:/ms-msdt:/javascript:）：降级为纯文本，不生成可点击链接。
      return <span className="text-text-2">{children}</span>;
    }
    // 外部链接一律新窗口打开，WebView 内不接管站外页面。
    return (
      <a
        href={safeHref}
        target="_blank"
        rel="noreferrer noopener"
        className="text-primary underline underline-offset-2 hover:text-accent-strong"
      >
        {children}
      </a>
    );
  },
  ul: ({ children }) => <ul className="mt-2 list-disc space-y-1 pl-5 marker:text-text-3">{children}</ul>,
  ol: ({ children }) => <ol className="mt-2 list-decimal space-y-1 pl-5 marker:text-text-3">{children}</ol>,
  li: ({ children }) => <li className="break-words pl-0.5">{children}</li>,
  blockquote: ({ children }) => (
    <blockquote className="mt-2 border-l-2 border-line pl-3 text-text-2">{children}</blockquote>
  ),
  h1: ({ children }) => <h1 className="mt-3 text-[15px] font-semibold text-text first:mt-0">{children}</h1>,
  h2: ({ children }) => <h2 className="mt-3 text-[14px] font-semibold text-text first:mt-0">{children}</h2>,
  h3: ({ children }) => <h3 className="mt-2.5 text-[13px] font-semibold text-text first:mt-0">{children}</h3>,
  h4: ({ children }) => (
    <h4 className="mt-2.5 text-[12.5px] font-semibold text-text first:mt-0">{children}</h4>
  ),
  strong: ({ children }) => <strong className="font-semibold text-text">{children}</strong>,
  em: ({ children }) => <em className="italic">{children}</em>,
  del: ({ children }) => <del className="text-text-3 line-through">{children}</del>,
  hr: () => <hr className="mt-3 border-line" />,
  // 表格外面套一层横向滚动，窄面板里不挤压正文列宽。
  table: ({ children }) => (
    <div className="mt-2 overflow-x-auto rounded-sm border border-line">
      <table className="w-full border-collapse text-[12px]">{children}</table>
    </div>
  ),
  thead: ({ children }) => <thead className="bg-surface-3">{children}</thead>,
  th: ({ children }) => (
    <th className="border-b border-line px-2 py-1 text-left font-semibold text-text">{children}</th>
  ),
  td: ({ children }) => <td className="border-t border-line px-2 py-1 align-top text-text-2">{children}</td>,
  img: ({ src, alt }) => {
    const safeSrc = typeof src === "string" ? safeMarkdownImageSrc(src) : undefined;
    if (!safeSrc) return null;
    return <img src={safeSrc} alt={alt ?? ""} className="mt-2 max-w-full rounded-sm" />;
  },
};

/** 助手正文。文本不变时整体跳过重渲染，流式期间只有新 token 的轮次会重解析。 */
export const MarkdownView = memo(function MarkdownView(props: { text: string; streaming?: boolean }) {
  // 流式收尾前围栏可能半截，临时补齐，避免整段被渲染成代码块。
  const source = props.streaming && hasOpenFence(props.text) ? `${props.text}\n\`\`\`` : props.text;

  // 超长回答默认折叠：整段塞进面板会把输入框顶出视野。
  // 用实际渲染高度判定而不是数字符数，窄面板与宽面板的判断才一致。
  const [expanded, setExpanded] = useState(false);
  const [overflowing, setOverflowing] = useState(false);
  const bodyRef = useRef<HTMLDivElement>(null);

  // 换了一条回答就回到折叠态，避免上一轮的展开状态串到这轮。
  useEffect(() => {
    setExpanded(false);
  }, [props.text]);

  // 流式期间不折叠；等最终文本落定后再量一次内容高度。
  useLayoutEffect(() => {
    const body = bodyRef.current;
    if (!body || props.streaming === true) {
      setOverflowing(false);
      return;
    }
    // scrollHeight 不受 maxHeight 裁切影响，折叠时也能量到完整内容。
    setOverflowing(shouldCollapse(body.scrollHeight));
  }, [props.text, props.streaming]);

  const collapsed = overflowing && !expanded && props.streaming !== true;

  return (
    <div className="mt-2 break-words text-[12.5px] leading-relaxed text-text first:mt-0">
      <div className="relative">
        <div
          ref={bodyRef}
          className={collapsed ? "overflow-hidden" : undefined}
          style={collapsed ? { maxHeight: COLLAPSED_MAX_HEIGHT } : undefined}
        >
          <ReactMarkdown remarkPlugins={[remarkGfm]} components={COMPONENTS}>
            {source}
          </ReactMarkdown>
        </div>
        {/* 底部渐隐提示下面还有内容；底色取气泡的 surface-2，不改动正文本身。 */}
        {collapsed ? (
          <div
            className="pointer-events-none absolute inset-x-0 bottom-0 h-16 bg-linear-to-t from-surface-2 to-transparent"
            aria-hidden="true"
          />
        ) : null}
      </div>
      {overflowing && props.streaming !== true ? (
        <Button
          variant="ghost"
          size="sm"
          type="button"
          className="mt-1 h-7 px-1.5 text-[11px] text-text-3"
          onClick={() => setExpanded((value) => !value)}
        >
          {expanded ? "收起" : "展开全文"}
        </Button>
      ) : null}
    </div>
  );
});
