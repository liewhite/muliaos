import { expect, test } from 'vitest'
import { quotable, withQuotes } from './quote'

test('没有引用时正文原样', () => {
  expect(withQuotes([], '你好')).toBe('你好')
})

test('引用每行加 >，空行只留 >，和正文之间空一行', () => {
  expect(withQuotes(['第一行\n\n第三行\n'], '这里不对')).toBe('> 第一行\n>\n> 第三行\n\n这里不对')
})

test('几段引用各成一块；正文空时只发引用', () => {
  expect(withQuotes(['甲', '乙'], '  ')).toBe('> 甲\n\n> 乙')
})

test('只选中空白不算', () => {
  expect(quotable(' \n ')).toBeNull()
  expect(quotable(' 一句 \n')).toBe('一句')
})
