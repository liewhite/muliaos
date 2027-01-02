import { useEffect, useState } from 'react'

/** 停手一会儿才算数，免得每个字都去查一次。 */
export function useSettled(text: string): string {
  const [settled, settle] = useState(text)
  useEffect(() => {
    const timer = setTimeout(() => settle(text), 250)
    return () => clearTimeout(timer)
  }, [text])
  return text === '' ? '' : settled
}
