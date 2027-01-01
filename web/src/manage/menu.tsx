import { useEffect, useRef, useState } from 'react'
import { type Route, url } from '../route'
import { Link } from '../ui'

/** 「管理」菜单里有什么。加一个页面就加一行。 */
const ITEMS: [string, Route][] = [
  ['agent', { page: 'manage', at: { kind: 'agents' } }],
  ['角色', { page: 'manage', at: { kind: 'roles' } }],
  ['触发器', { page: 'triggers' }],
  ['AI 资源', { page: 'manage', at: { kind: 'memories' } }],
  ['页面', { page: 'manage', at: { kind: 'sites' } }],
  ['MCP', { page: 'manage', at: { kind: 'mcp' } }],
  ['客户端', { page: 'manage', at: { kind: 'clients' } }],
  ['工作历史', { page: 'history' }],
  ['用量', { page: 'usage' }],
  ['设置', { page: 'settings' }],
]

export function Menu({ active }: { active: boolean }) {
  const [open, setOpen] = useState(false)
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!open) return
    const outside = (e: PointerEvent) => {
      if (e.target instanceof Node && box.current?.contains(e.target) !== true) setOpen(false)
    }
    const escape = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false)
    }
    addEventListener('pointerdown', outside)
    addEventListener('keydown', escape)
    return () => {
      removeEventListener('pointerdown', outside)
      removeEventListener('keydown', escape)
    }
  }, [open])
  return (
    <div ref={box} className="relative">
      <button
        type="button"
        aria-expanded={open}
        aria-controls="manage-menu"
        onClick={() => setOpen(!open)}
        className={`button button--sm ${active ? 'button--secondary' : 'button--ghost'}`}
      >
        管理 <span aria-hidden>▾</span>
      </button>
      {open && (
        <ul id="manage-menu" onClick={() => setOpen(false)} className="absolute top-full left-0 z-20 mt-1 w-40 rounded-2xl border border-separator bg-surface p-1.5 shadow-lg">
          {ITEMS.map(([name, to]) => (
            <li key={name}>
              <Link to={to} current={location.pathname === url(to)} className="block rounded-xl px-3 py-2.5 text-sm hover:bg-surface-hover aria-[current=page]:text-accent">
                {name}
              </Link>
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}
