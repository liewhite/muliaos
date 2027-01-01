import DOMPurify from 'dompurify'
import { Marked } from 'marked'
import { memo, useMemo } from 'react'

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

const purify = DOMPurify()
purify.addHook('afterSanitizeAttributes', (node) => {
  if (node.tagName === 'A') {
    node.setAttribute('target', '_blank')
    node.setAttribute('rel', 'noopener noreferrer')
  }
})

const FORBIDDEN = { FORBID_TAGS: ['style', 'form', 'input', 'button', 'img', 'svg', 'video', 'audio'], FORBID_ATTR: ['style', 'class', 'id'] }

export const Markdown = memo(function Markdown({ text }: { text: string }) {
  const html = useMemo(() => purify.sanitize(marked.parse(text, { async: false }), FORBIDDEN), [text])
  return (
    <div
      className="prose prose-sm dark:prose-invert max-w-none break-words prose-pre:overflow-x-auto"
      dangerouslySetInnerHTML={{ __html: html }}
    />
  )
})
