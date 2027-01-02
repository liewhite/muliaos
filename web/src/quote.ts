// 引用：会话里选中的一段文字，发出时以 Markdown 引用块（`> …`）接在消息开头，模型看到的是普通文本。

/** 一段引用写成 Markdown 引用块：每行前加 `> `，空行只留 `>`。 */
function block(quote: string): string {
  return quote
    .trim()
    .split(/\r?\n/)
    .map((line) => (line.trim() === '' ? '>' : `> ${line}`))
    .join('\n')
}

/** 引用在前、正文在后，之间空一行；没有引用就是正文本身。 */
export function withQuotes(quotes: string[], text: string): string {
  const head = quotes.map(block).join('\n\n')
  if (head === '') return text
  return text.trim() === '' ? head : `${head}\n\n${text}`
}

/** 选中的文字能不能引用：去掉首尾空白后不是空的。 */
export const quotable = (selected: string): string | null => (selected.trim() === '' ? null : selected.trim())
