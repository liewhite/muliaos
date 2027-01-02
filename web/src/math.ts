// 把模型输出里的公式整理成 KaTeX 扩展能无歧义解析的形式。只在代码之外处理。纯函数。
//
// 扩展只认 `$…$` 与 `$$…$$`，模型却常写 `\(…\)` 与 `\[…\]`；而且单个 `$` 在普通文本里多半是价格。规则：
// - 已有的 `$$…$$` 原样保留。
// - `\[…\]` 独占一行（前面可以有缩进或引用符号 >）时转成块级公式并保留前缀；不独占一行时转成行内的 `$…$`。`\(…\)` 转成行内的 `$…$`。
// - `\[` 与 `\(` 也是 Markdown 合法的转义（如引用编号 `\[1\]`）：括号里不像公式（没有字母、\、^、_、=、{}）就不转换。
// - 单个 `$` 按 Pandoc 的规则判定：开头的 `$` 右边紧跟非空白，结尾的 `$` 左边紧跟非空白、后面不是数字，所以「$20,000 和 $30,000」不是公式。
//   不成对的 `$` 一律转义成字面的 `$`。
//
// 代码按 CommonMark 识别：``` 或 ~~~ 开头的围栏代码块（没闭合就到文末，流式输出中途也不改代码），以及按反引号个数配对的行内代码。

const FENCE = /^ {0,3}(`{3,}|~{3,})/
const INLINE_CODE = /(`+)(?:(?!\1)[\s\S])*?\1(?!`)/g
const LOOKS_LIKE_MATH = /[A-Za-z\\^_={}]/
const hole = (i: number) => `\uE000${i}\uE001`
const HOLES = /\uE000(\d+)\uE001/g
const HAS_HOLE = /\uE000\d+\uE001/

type Piece = { code: boolean; text: string }

/** 按行切成围栏代码块与其余部分；按顺序用换行连回去就是原文。 */
function splitFences(text: string): Piece[] {
  const pieces: Piece[] = []
  let lines: string[] = []
  let code = false
  let fence: { char: string; length: number } | null = null
  const flush = (next: boolean) => {
    if (lines.length > 0) pieces.push({ code, text: lines.join('\n') })
    lines = []
    code = next
  }
  for (const line of text.split('\n')) {
    const marker = FENCE.exec(line)?.[1]
    if (fence === null && marker !== undefined) {
      flush(true)
      lines.push(line)
      fence = { char: marker[0] ?? '', length: marker.length }
    } else if (fence !== null && marker !== undefined && marker[0] === fence.char && marker.length >= fence.length && line.trim() === marker) {
      lines.push(line)
      flush(false)
      fence = null
    } else lines.push(line)
  }
  flush(false)
  return pieces
}

function prose(text: string): string {
  const holes: string[] = []
  const keep = (s: string) => {
    holes.push(s)
    return hole(holes.length - 1)
  }
  const isMath = (s: string) => LOOKS_LIKE_MATH.test(s)
  let out = text.replace(INLINE_CODE, keep)
  out = out.replace(/\$\$[\s\S]+?\$\$/g, keep)
  out = out.replace(/^([ \t]*(?:>[ \t]?)*)\\\[([\s\S]+?)\\\][ \t]*$/gm, (all, prefix: string, math: string) =>
    isMath(math) ? keep(`${prefix}$$\n${prefix}${math.trim()}\n${prefix}$$`) : all,
  )
  out = out.replace(/\\\[([^\n]+?)\\\]/g, (all, math: string) => (isMath(math) ? keep(`$${math.trim()}$`) : all))
  out = out.replace(/\\\(([^\n]+?)\\\)/g, (all, math: string) => (isMath(math) ? keep(`$${math.trim()}$`) : all))
  out = out.replace(/(?<![\\$])\$(?=[^\s$])(?:[^$\\\n]|\\.)+?(?<=\S)\$(?![\d$])/g, keep)
  out = out.replace(/(?<!\\)\$/g, '\\$')
  while (HAS_HOLE.test(out)) out = out.replace(HOLES, (_, i: string) => holes[Number(i)] ?? '')
  return out
}

export function normalizeMath(text: string): string {
  return splitFences(text)
    .map((p) => (p.code ? p.text : prose(p.text)))
    .join('\n')
}
