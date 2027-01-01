import { Marked, type Tokens } from 'marked'

const escape = (text: string) => text.replace(/[&<>"]/g, (c) => `&#${c.charCodeAt(0)};`)

const marked = new Marked({
  gfm: true,
  breaks: true,
  renderer: {
    // 模型写的 HTML 照原文显示，不当作页面的一部分
    html: ({ text }) => escape(text),
    // 图片显示成链接：自动去取外面的图片，地址里可以夹带数据
    image: ({ href, text }) => `<a href="${escape(href)}">${escape(text || href)}</a>`,
  },
})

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
export const html = (text: string) => marked.parse(text, { async: false })
