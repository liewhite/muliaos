import hljs from 'highlight.js/lib/common'
import { Marked, type Tokens } from 'marked'
import markedKatex from 'marked-katex-extension'
import { normalizeMath } from './math'

const escape = (text: string) => text.replace(/[&<>"]/g, (c) => `&#${c.charCodeAt(0)};`)

const marked = new Marked({
  gfm: true,
  breaks: true,
  renderer: {
    // 模型写的 HTML 照原文显示，不当作页面的一部分
    html: ({ text }) => escape(text),
    // 图片显示成链接：自动去取外面的图片，地址里可以夹带数据
    image: ({ href, text }) => `<a href="${escape(href)}">${escape(text || href)}</a>`,
    // 写明了语言且认得的才高亮；highlight.js 的输出已经转义
    code: ({ text, lang }) => {
      const language = lang?.trim().split(/\s+/)[0] ?? ''
      const highlighted = language !== '' && hljs.getLanguage(language) !== undefined ? hljs.highlight(text, { language, ignoreIllegals: true }).value : escape(text)
      return `<pre><code class="hljs">${highlighted.replace(/\n$/, '')}\n</code></pre>\n`
    },
  },
})

// 公式只出 MathML：不用带 style 的 HTML 排版，页面里就不用放开 style
marked.use(markedKatex({ throwOnError: false, nonStandard: true, output: 'mathml' }))

/** 要转义的；写成 `&lt;` 的已经是实体，留着。 */
const LITERAL = /[<>"]|&(?!#\d{1,7};|#[xX][\da-fA-F]{1,6};|\w+;)/g

/** 正文里的 #12 是看板上的 issue。链接里的文字不动。 */
const inLinks = new WeakSet<object>()
marked.use({
  walkTokens(token) {
    if (token.type === 'link' || inLinks.has(token)) for (const inner of (token as Tokens.Link).tokens ?? []) inLinks.add(inner)
  },
  renderer: {
    text(token) {
      if ('tokens' in token && token.tokens) return this.parser.parseInline(token.tokens)
      const text = 'escaped' in token && token.escaped ? token.text : token.text.replace(LITERAL, escape)
      return inLinks.has(token) ? text : text.replace(/(?<![\w/&#])#(\d{1,9})(?!\w)/g, '<a href="/issues/$1">#$1</a>')
    },
  },
})

/** 还没去掉不该有的，不能直接放进页面。 */
export const html = (text: string) => marked.parse(normalizeMath(text), { async: false })
