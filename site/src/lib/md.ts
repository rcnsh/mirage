// Inline Markdown from the repo's docs (code, emphasis, links) as HTML, for `set:html`. Text is
// escaped first, so only these three forms become markup. Relative links point at the repo, or at
// the docs site for text from docs/, which is built from it.
import { blob, docs } from "./facts";

const escape = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/** `file` is the repo path the text came from, for its `#anchor` links. */
export function inline(text: string, file = "FINDINGS.md"): string {
  return escape(text)
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/\*([^*]+)\*/g, "<em>$1</em>")
    .replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_, label: string, href: string) => {
      // A relative link resolves against the file it came from, as GitHub or the docs site resolves it.
      const page = file.startsWith("docs/") ? `${docs}/${file.slice(5).replace(/\.md$/, "").replace(/^index$/, "")}` : null;
      const resolved = new URL(href, page ?? `https://repo/${file}`);
      const url = /^https?:/.test(href) ? href : page ? resolved.href : blob(resolved.pathname.slice(1) + resolved.hash);
      return `<a class="link" href="${url}">${label}</a>`;
    });
}

/** Visible copy never carries an em or en dash (the site's copy rule); the docs' few become commas. */
export const undash = (s: string) => s.replace(/\s*[–—]\s*/g, ", ");

const small = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve"];
/** A count as the docs write it: words up to twelve, figures above. */
export const words = (n: number) => small[n] ?? String(n);
export const capital = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
