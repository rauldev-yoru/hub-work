import { memo } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { cn } from "../lib/cn";

/**
 * Agent text as Markdown (GFM: tables, task lists, strikethrough, autolinks).
 * Safe by default: react-markdown never renders raw HTML (no rehype-raw) and
 * drops `javascript:` URLs. Images are NOT loaded (remote content): they show
 * as a link. Code blocks and tables scroll inside their own box, never the page.
 * Import it only from lazy module chunks (it pulls the remark/micromark stack).
 */
const components: Components = {
  a: ({ node: _n, href, children, ...rest }) => (
    <a {...rest} href={href} target="_blank" rel="noopener noreferrer" className="text-accent-soft underline decoration-accent/40 underline-offset-2 [overflow-wrap:anywhere] hover:decoration-accent-soft">
      {children}
    </a>
  ),
  img: ({ src, alt }) =>
    typeof src === "string" && src ? (
      <a href={src} target="_blank" rel="noopener noreferrer" className="text-accent-soft underline decoration-accent/40 underline-offset-2 [overflow-wrap:anywhere]">
        [imagen{alt ? `: ${alt}` : ""}]
      </a>
    ) : (
      <span className="text-muted">[imagen{alt ? `: ${alt}` : ""}]</span>
    ),
  h1: ({ node: _n, ...p }) => <h3 {...p} className="mt-3 mb-1.5 text-[1.15em] font-semibold tracking-tight first:mt-0" />,
  h2: ({ node: _n, ...p }) => <h4 {...p} className="mt-3 mb-1.5 text-[1.08em] font-semibold tracking-tight first:mt-0" />,
  h3: ({ node: _n, ...p }) => <h5 {...p} className="mt-2.5 mb-1 font-semibold first:mt-0" />,
  h4: ({ node: _n, ...p }) => <h6 {...p} className="mt-2.5 mb-1 font-semibold first:mt-0" />,
  h5: ({ node: _n, ...p }) => <h6 {...p} className="mt-2 mb-1 font-semibold first:mt-0" />,
  h6: ({ node: _n, ...p }) => <h6 {...p} className="mt-2 mb-1 font-semibold text-muted first:mt-0" />,
  p: ({ node: _n, ...p }) => <p {...p} className="my-1.5 [overflow-wrap:anywhere] first:mt-0 last:mb-0" />,
  ul: ({ node: _n, className, ...p }) => <ul {...p} className={cn("my-1.5 pl-5", className?.includes("contains-task-list") ? "list-none pl-1" : "list-disc")} />,
  ol: ({ node: _n, ...p }) => <ol {...p} className="my-1.5 list-decimal pl-5" />,
  li: ({ node: _n, ...p }) => <li {...p} className="my-0.5 [overflow-wrap:anywhere] marker:text-muted [&>input]:mr-1.5 [&>input]:align-[-1px] [&>input]:accent-accent" />,
  blockquote: ({ node: _n, ...p }) => <blockquote {...p} className="my-2 border-l-2 border-accent/50 pl-3 text-muted" />,
  hr: () => <hr className="my-3 border-line" />,
  // fenced block: the box scrolls horizontally, the page never does
  pre: ({ node: _n, ...p }) => <pre {...p} className="my-2 max-w-full overflow-x-auto rounded-xl border border-line bg-bg/70 px-3 py-2.5 font-mono text-[12.5px] leading-5 [&>code]:bg-transparent [&>code]:p-0 [&>code]:whitespace-pre" />,
  // inline code (inside <pre> the rule above resets it)
  code: ({ node: _n, className, ...p }) => <code {...p} className={cn("rounded bg-surface-3 px-1 py-px font-mono text-[0.9em] [overflow-wrap:anywhere]", className)} />,
  table: ({ node: _n, ...p }) => (
    <div className="my-2 max-w-full overflow-x-auto rounded-xl border border-line">
      <table {...p} className="w-full border-collapse text-[0.92em]" />
    </div>
  ),
  th: ({ node: _n, style, ...p }) => <th {...p} style={style} className="border-b border-line bg-surface-3/60 px-2.5 py-1.5 text-left font-semibold whitespace-nowrap" />,
  // code spans in cells never break mid-token: the table grows and scrolls inside its box
  td: ({ node: _n, style, ...p }) => <td {...p} style={style} className="border-b border-line px-2.5 py-1.5 align-top [tr:last-child>&]:border-b-0 [&_code]:whitespace-nowrap [&_code]:[overflow-wrap:normal]" />,
};

const plugins = [remarkGfm];

/** Memoized on the text: a streaming bubble re-parses only when its text changes. */
export const Markdown = memo(function Markdown({ text, className }: { text: string; className?: string }) {
  return (
    <div className={cn("min-w-0 break-words", className)} data-md>
      <ReactMarkdown remarkPlugins={plugins} components={components}>
        {text}
      </ReactMarkdown>
    </div>
  );
});
