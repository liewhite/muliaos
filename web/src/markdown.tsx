import DOMPurify from 'dompurify'
import { memo, useMemo } from 'react'
import { html } from './marked'
import { go } from './route'

const issue = (link: Element) => /^\/issues\/(\d+)$/.exec(link.getAttribute('href') ?? '')?.[1]

const purify = DOMPurify()
purify.addHook('afterSanitizeAttributes', (node) => {
  if (node.tagName === 'A' && issue(node) === undefined) {
    node.setAttribute('target', '_blank')
    node.setAttribute('rel', 'noopener noreferrer')
  }
})

// 页面的 class 不许模型用（能把内容摆成页面的样子），只留代码高亮的
const HIGHLIGHT = /^(hljs[\w-]*|[a-z]+_)( (hljs[\w-]*|[a-z]+_))*$/
purify.addHook('uponSanitizeAttribute', (_, data) => {
  if (data.attrName === 'class' && HIGHLIGHT.test(data.attrValue)) data.forceKeepAttr = true
})

const FORBIDDEN = {
  FORBID_TAGS: ['style', 'form', 'input', 'button', 'img', 'svg', 'video', 'audio'],
  FORBID_ATTR: ['style', 'class', 'id'],
  // KaTeX 的 MathML 把 TeX 原文放在 annotation 里，浏览器不显示；去掉这两个标签的话原文会露出来
  ADD_TAGS: ['semantics', 'annotation'],
}

/** 指到看板的链接在这一页里打开。 */
function follow(e: React.MouseEvent) {
  const link = e.target instanceof Element ? e.target.closest('a') : null
  const id = link === null ? undefined : issue(link)
  if (id === undefined || e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return
  e.preventDefault()
  go({ page: 'issue', id: Number(id) })
}

export const Markdown = memo(function Markdown({ text }: { text: string }) {
  const clean = useMemo(() => purify.sanitize(html(text), FORBIDDEN), [text])
  return (
    <div
      className="prose prose-sm dark:prose-invert max-w-none break-words prose-pre:overflow-x-auto"
      onClick={follow}
      dangerouslySetInnerHTML={{ __html: clean }}
    />
  )
})
