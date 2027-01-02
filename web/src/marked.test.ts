import { expect, test } from 'vitest'
import { html } from './marked'
import { normalizeMath } from './math'

test('#数字 指到看板上的 issue', () => {
  const link = (id: number) => `<a href="/issues/${id}">#${id}</a>`
  expect(html('见 #12，还有#3。')).toBe(`<p>见 ${link(12)}，还有${link(3)}。</p>\n`)
  expect(html('#7 做完了')).toBe(`<p>${link(7)} 做完了</p>\n`)
  expect(html('**#7** 和 *看 #3*')).toBe(`<p><strong>${link(7)}</strong> 和 <em>看 ${link(3)}</em></p>\n`)
  expect(html('- #7')).toBe(`<ul>\n<li>${link(7)}</li>\n</ul>\n`)
  expect(html("'#7'")).toContain(link(7))
  expect(html('&lt;b&gt; &amp; a & b <b>')).toBe('<p>&lt;b&gt; &amp; a &#38; b &#60;b&#62;</p>\n')
  expect(html('&#39;')).toBe("<p>'</p>\n")
  for (const plain of ['abc#12', '`#12`', '#12ab', 'https://example.com/#12', '[看 #12](https://example.com)', 'C#7', '**C**#7ab', '[**#7**](https://example.com)']) {
    expect(html(plain)).not.toContain('/issues/')
  }
})

test('公式：\\( \\) 与 \\[ \\] 换成 $，价格里的 $ 转义，代码不动', () => {
  expect(normalizeMath('面积 \\(a^2\\) 元')).toBe('面积 $a^2$ 元')
  expect(normalizeMath('$20,000 和 $30,000')).toBe('\\$20,000 和 \\$30,000')
  expect(normalizeMath('引用 \\[1\\]')).toBe('引用 \\[1\\]')
  expect(normalizeMath('```\n$x$ \\(y\\)\n```')).toBe('```\n$x$ \\(y\\)\n```')
  expect(normalizeMath('`$a$` 与 $b$')).toBe('`$a$` 与 $b$')
  expect(normalizeMath('> \\[x^2\\]')).toBe('> $$\n> x^2\n> $$')
})

test('公式出 MathML，写明语言的代码块高亮', () => {
  expect(html('面积 $a^2$')).toContain('<math')
  expect(html('$20 和 $30')).not.toContain('<math')
  expect(html('```rust\nfn main() {}\n```')).toContain('<span class="hljs-keyword">fn</span>')
  expect(html('```\n<b>\n```')).toBe('<pre><code class="hljs">&#60;b&#62;\n</code></pre>\n')
})
