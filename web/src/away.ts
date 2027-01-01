/** 在后台多久就断开 */
export const AWAY = 60_000

type Page = Pick<Document, 'visibilityState' | 'addEventListener' | 'removeEventListener'>

/**
 * 页面在后台久了就 `leave`，回来时 `back`。一开始当作连着。
 * 后台的计时器会被冻住，所以回来时再按时刻核对一次：那时连接多半已经死了，只是还没报错。
 */
export function watchAway(page: Page, leave: () => void, back: () => void): () => void {
  let since: number | null = null
  let timer: ReturnType<typeof setTimeout> | undefined
  const look = () => {
    if (page.visibilityState === 'hidden') {
      since ??= Date.now()
      clearTimeout(timer)
      timer = setTimeout(leave, AWAY)
      return
    }
    clearTimeout(timer)
    const long = since !== null && Date.now() - since >= AWAY
    since = null
    if (long) {
      leave()
      back()
    }
  }
  page.addEventListener('visibilitychange', look)
  look()
  return () => {
    clearTimeout(timer)
    page.removeEventListener('visibilitychange', look)
  }
}
