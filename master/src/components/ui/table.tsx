// shadcn/ui Table：纯语义表格壳。只负责边框、行高、悬停底色，
// 排序/筛选/分页仍由页面自己控制。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 表格外层：横向溢出时可滚动，不撑破面板。 */
function Table({ className, ...props }: React.ComponentProps<"table">) {
  return (
    <div data-slot="table-container" className="relative w-full overflow-x-auto">
      <table
        data-slot="table"
        className={cn("w-full border-collapse text-[12.5px] text-text", className)}
        {...props}
      />
    </div>
  );
}

/** 表头容器：底部一条分隔线。 */
function TableHeader({ className, ...props }: React.ComponentProps<"thead">) {
  return <thead data-slot="table-header" className={cn("bg-surface-2", className)} {...props} />;
}

/** 表体。 */
function TableBody({ className, ...props }: React.ComponentProps<"tbody">) {
  return <tbody data-slot="table-body" className={cn("", className)} {...props} />;
}

/** 页脚：常用于合计行。 */
function TableFooter({ className, ...props }: React.ComponentProps<"tfoot">) {
  return (
    <tfoot
      data-slot="table-footer"
      className={cn("border-t border-line bg-surface-2 font-semibold", className)}
      {...props}
    />
  );
}

/** 行：悬停高亮，选中态由调用方加 data-state。 */
function TableRow({ className, ...props }: React.ComponentProps<"tr">) {
  return (
    <tr
      data-slot="table-row"
      className={cn("transition-colors hover:bg-surface-2 data-[state=selected]:bg-accent-soft", className)}
      {...props}
    />
  );
}

/** 表头单元格：小号灰字，左对齐为默认。 */
function TableHead({ className, ...props }: React.ComponentProps<"th">) {
  return (
    <th
      data-slot="table-head"
      className={cn(
        "h-8 px-3 text-left align-middle text-[11px] font-semibold text-text-3 whitespace-nowrap",
        className,
      )}
      {...props}
    />
  );
}

/** 数据单元格。 */
function TableCell({ className, ...props }: React.ComponentProps<"td">) {
  return (
    <td
      data-slot="table-cell"
      className={cn("border-b border-line/70 px-3 py-2 align-middle", className)}
      {...props}
    />
  );
}

/** 表标题：<caption> 语义，屏幕阅读器可读。 */
function TableCaption({ className, ...props }: React.ComponentProps<"caption">) {
  return (
    <caption
      data-slot="table-caption"
      className={cn("mt-2 text-[11.5px] text-text-3", className)}
      {...props}
    />
  );
}

export { Table, TableHeader, TableBody, TableFooter, TableRow, TableHead, TableCell, TableCaption };
