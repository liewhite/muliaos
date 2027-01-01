import { expect, test } from 'vitest'
import { html } from './marked'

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
