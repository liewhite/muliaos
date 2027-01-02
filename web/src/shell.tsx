import {
  Bell,
  Bot,
  Boxes,
  ChartColumn,
  ChevronLeft,
  History,
  LayoutDashboard,
  type LucideIcon,
  Menu,
  MessageSquare,
  Monitor,
  Plus,
  Settings,
  ShieldCheck,
  SquareKanban,
  Zap,
} from 'lucide-react'
import { type ReactNode, useEffect, useSyncExternalStore } from 'react'
import type { Route } from './route'
import { IconBtn, Link } from './ui'

/** 导航里的一项属于哪一块：同一块里的页面都让这一项亮着。 */
export type Section =
  | 'sessions'
  | 'issues'
  | 'pages'
  | 'notices'
  | 'agents'
  | 'triggers'
  | 'usage'
  | 'history'
  | 'assets'
  | 'roles'
  | 'clients'
  | 'settings'

export function sectionOf(route: Route): Section {
  switch (route.page) {
    case 'home':
    case 'new':
    case 'session':
      return 'sessions'
    case 'issues':
    case 'graph':
    case 'newIssue':
    case 'issue':
      return 'issues'
    case 'triggers':
    case 'newTrigger':
    case 'trigger':
      return 'triggers'
    case 'notices':
      return 'notices'
    case 'settings':
      return 'settings'
    case 'history':
      return 'history'
    case 'usage':
      return 'usage'
    case 'manage':
      switch (route.at.kind) {
        case 'agents':
        case 'newAgent':
        case 'agent':
        case 'folder':
        case 'file':
          return 'agents'
        case 'roles':
        case 'newRole':
        case 'role':
          return 'roles'
        case 'sites':
        case 'site':
          return 'pages'
        case 'clients':
          return 'clients'
        case 'memories':
        case 'newMemory':
        case 'memory':
        case 'skills':
        case 'newSkill':
        case 'skill':
        case 'secrets':
        case 'newSecret':
        case 'secret':
        case 'mcp':
          return 'assets'
      }
  }
}

type NavItem = { to: Route; label: string; Icon: LucideIcon; section: Section | null }

/** 首页导航（手机底栏、桌面左侧栏）：五项，新会话居中画成圆形主按钮。 */
const ACTIVITY: NavItem[] = [
  { to: { page: 'home' }, label: '会话', Icon: MessageSquare, section: 'sessions' },
  { to: { page: 'issues' }, label: 'Issues', Icon: SquareKanban, section: 'issues' },
  { to: { page: 'new' }, label: '新会话', Icon: Plus, section: null },
  { to: { page: 'manage', at: { kind: 'sites' } }, label: '页面', Icon: LayoutDashboard, section: 'pages' },
  { to: { page: 'notices' }, label: '通知', Icon: Bell, section: 'notices' },
]

/** 管理菜单：配置类页面。 */
const ADMIN: [string, NavItem[]][] = [
  [
    '运行',
    [
      { to: { page: 'manage', at: { kind: 'agents' } }, label: 'Agents', Icon: Bot, section: 'agents' },
      { to: { page: 'triggers' }, label: '触发器', Icon: Zap, section: 'triggers' },
      { to: { page: 'usage' }, label: 'Token 用量', Icon: ChartColumn, section: 'usage' },
      { to: { page: 'history' }, label: '工作历史', Icon: History, section: 'history' },
      { to: { page: 'manage', at: { kind: 'clients' } }, label: '客户端', Icon: Monitor, section: 'clients' },
    ],
  ],
  [
    '资源',
    [
      { to: { page: 'manage', at: { kind: 'skills' } }, label: 'AI 资产', Icon: Boxes, section: 'assets' },
      { to: { page: 'manage', at: { kind: 'roles' } }, label: '角色', Icon: ShieldCheck, section: 'roles' },
    ],
  ],
  ['本设备', [{ to: { page: 'settings' }, label: '设置', Icon: Settings, section: 'settings' }]],
]

const ADMIN_SECTIONS = new Set<Section>(ADMIN.flatMap(([, items]) => items.flatMap((it) => (it.section === null ? [] : [it.section]))))

// ---- 管理抽屉开没开：全站一份 ----
let drawerOpen = false
const drawerMoved = new EventTarget()
function setDrawer(open: boolean) {
  drawerOpen = open
  drawerMoved.dispatchEvent(new window.Event('moved'))
}
export const openAdminMenu = () => setDrawer(true)
function useDrawer(): boolean {
  return useSyncExternalStore(
    (changed) => {
      drawerMoved.addEventListener('moved', changed)
      return () => drawerMoved.removeEventListener('moved', changed)
    },
    () => drawerOpen,
  )
}

function AdminNav({ section }: { section: Section }) {
  return (
    <nav aria-label="管理" className="flex flex-col gap-4 p-3">
      {ADMIN.map(([title, items]) => (
        <div key={title} className="flex flex-col gap-0.5">
          <div className="px-3 pb-1 text-xs font-medium text-muted">{title}</div>
          {items.map((it) => {
            const on = it.section === section
            return (
              <Link
                key={it.label}
                to={it.to}
                current={on}
                onClick={() => setDrawer(false)}
                className={`flex items-center gap-3 rounded-lg px-3 py-2 text-sm transition-colors ${on ? 'bg-accent/10 font-medium text-accent' : 'hover:bg-surface-hover'}`}
              >
                <it.Icon className="size-4 shrink-0" aria-hidden />
                <span className="truncate">{it.label}</span>
              </Link>
            )
          })}
        </div>
      ))}
    </nav>
  )
}

/** 首页导航的一项；通知带角标（未读通知加待你处理的件数）。 */
function TabLink({ item, section, badge, extra }: { item: NavItem; section: Section; badge: number; extra: string }) {
  if (item.section === null)
    return (
      <Link to={item.to} label={item.label} className={`flex items-center justify-center ${extra}`}>
        <span className="flex size-11 items-center justify-center rounded-full bg-accent text-accent-foreground shadow-md transition-transform active:scale-95">
          <item.Icon className="size-6" aria-hidden />
        </span>
      </Link>
    )
  const on = item.section === section
  return (
    <Link to={item.to} current={on} className={`flex flex-col items-center justify-center gap-0.5 text-[11px] ${extra} ${on ? 'text-accent' : 'text-muted'}`}>
      <span className="relative">
        <item.Icon className="size-5" aria-hidden />
        {item.section === 'notices' && badge > 0 && (
          <span className="absolute -top-1.5 left-3 min-w-4 rounded-full bg-danger px-1 text-center text-[10px] leading-4 text-danger-foreground">
            {badge > 99 ? '99+' : badge}
            <span className="sr-only">条未读或待处理</span>
          </span>
        )}
      </span>
      <span>{item.label}</span>
    </Link>
  )
}

/** 登录后的界面。手机：页面 + 底部导航，页面头部左上角打开管理抽屉。桌面（md 起）：左侧窄栏 + 页面；管理类页面在 lg 起多一列常驻的管理菜单。 */
export function Shell({ route, badge, banners, children }: { route: Route; badge: number; banners: ReactNode; children: ReactNode }) {
  const section = sectionOf(route)
  const drawer = useDrawer()
  // 换了页面就收起抽屉
  const path = location.pathname
  useEffect(() => setDrawer(false), [path])
  useEffect(() => {
    if (!drawer) return
    const escape = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setDrawer(false)
    }
    addEventListener('keydown', escape)
    return () => removeEventListener('keydown', escape)
  }, [drawer])
  return (
    <div className="flex h-full flex-col md:flex-row">
      <nav
        aria-label="动态"
        className="hidden w-16 shrink-0 flex-col items-center gap-1 border-r border-separator bg-surface pt-[calc(env(safe-area-inset-top)+0.5rem)] pb-2 md:flex"
      >
        <IconBtn Icon={Menu} label="管理菜单" size="md" onClick={() => setDrawer(true)} />
        <div className="my-1 h-px w-8 bg-separator" />
        {ACTIVITY.map((it) => (
          <TabLink key={it.label} item={it} section={section} badge={badge} extra="h-14 w-14 rounded-lg hover:bg-surface-hover" />
        ))}
      </nav>
      {ADMIN_SECTIONS.has(section) && (
        <aside className="hidden w-56 shrink-0 flex-col border-r border-separator bg-surface lg:flex">
          <div className="border-b border-separator px-6 pt-[calc(env(safe-area-inset-top)+0.5rem)] pb-2 text-lg leading-8 font-semibold">管理</div>
          <div className="min-h-0 flex-1 overflow-y-auto">
            <AdminNav section={section} />
          </div>
        </aside>
      )}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {banners}
        <div className="min-h-0 flex-1">{children}</div>
        <nav aria-label="动态" className="flex border-t border-separator bg-surface pb-[env(safe-area-inset-bottom)] md:hidden">
          {ACTIVITY.map((it) => (
            <TabLink key={it.label} item={it} section={section} badge={badge} extra="h-14 flex-1" />
          ))}
        </nav>
      </div>
      {drawer && (
        <div className="fixed inset-0 z-50 bg-black/40" onClick={(e) => e.target === e.currentTarget && setDrawer(false)}>
          <div
            role="dialog"
            aria-label="管理菜单"
            className="absolute inset-y-0 left-0 flex w-72 max-w-[85vw] flex-col bg-overlay pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)] shadow-xl"
          >
            <div className="px-6 pt-4 pb-2 text-lg font-semibold">管理</div>
            <div className="min-h-0 flex-1 overflow-y-auto">
              <AdminNav section={section} />
            </div>
          </div>
        </div>
      )}
    </div>
  )
}

/** 一页：头部（手机上的管理菜单按钮、返回、标题、操作）+ 滚动的内容 + 固定在底部的 footer。
 * `wide`：内容不限宽、不加内边距（如横向滚动的看板），由页面自己排版。 */
export function Page({
  title,
  back,
  actions,
  footer,
  wide = false,
  children,
}: {
  title: ReactNode
  back?: Route
  actions?: ReactNode
  footer?: ReactNode
  wide?: boolean
  children: ReactNode
}) {
  return (
    <div className="flex h-full flex-col">
      <PageHeader title={title} back={back} actions={actions} />
      <main className="min-h-0 flex-1 overflow-y-auto">
        {wide ? children : <div className="mx-auto flex w-full max-w-3xl flex-col gap-3 px-4 py-3">{children}</div>}
      </main>
      {footer}
    </div>
  )
}

export function PageHeader({ title, back, actions }: { title: ReactNode; back?: Route | undefined; actions?: ReactNode }) {
  return (
    <header className="flex items-center gap-2 border-b border-separator bg-surface px-3 pt-[calc(env(safe-area-inset-top)+0.5rem)] pb-2">
      {/* 手机上每个页面左上角都有管理菜单（二级页面也是，在返回前）；桌面端左侧栏已有同一个按钮 */}
      <IconBtn Icon={Menu} label="管理菜单" className="md:hidden" onClick={() => setDrawer(true)} />
      {back !== undefined && <IconBtn Icon={ChevronLeft} label="返回" to={back} />}
      <h1 className="min-w-0 flex-1 truncate text-lg font-semibold">{title}</h1>
      <div className="flex items-center gap-2">{actions}</div>
    </header>
  )
}
