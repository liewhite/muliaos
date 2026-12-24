package muliao.web.pages.sessions

import com.raquo.laminar.api.L.*
import muliao.contract.*
import muliao.web.core.*
import muliao.web.ui.*

import scala.concurrent.Future

import Http.ec
import Model.*

/** 会话列表（首页左列）：没选 agent 时是 agent 头像网格（角标显示运行、等待、未读），点头像换成那个 agent 的会话列表。 */
object SessionList:
  /** 一页的会话数（服务端上限 200）。 */
  private val PageSize = 200

  // 选中的分类跨刷新记住（不放地址：宽屏分屏时右侧切会话会换掉地址）
  private val filter = Stored.choice("muliao.sessions.filter", Filter.values.toList, Filter.Chat)

  /** 取够 `count` 条：第一页之后按游标接着取。 */
  private def fetch(agent: Option[AgentId], filter: Filter, keyword: String, count: Int): Future[List[SessionSummary]] =
    def loop(before: Option[Long], acc: List[SessionSummary]): Future[List[SessionSummary]] =
      Http
        .call(SessionsApi.list)(SessionQuery(agent, filter.origins, Option(keyword).filter(_.nonEmpty), before, Some(PageSize)))
        .flatMap { page =>
          val all = acc ++ page.items.filterNot(s => acc.exists(_.id == s.id))
          page.next match
            case Some(n) if all.size < count => loop(Some(n), all)
            case _                           => Future.successful(all)
        }
    loop(None, Nil)

  /** 一个左列页面的会话：随分类与搜索框（输入停下 300ms 后搜标题与消息全文）取，满了在底下给「显示更多」。 */
  private final class Listing(agent: Option[AgentId]):
    val text    = Var("")
    val keyword = text.signal.updates.debounce(300).map(_.trim).toSignal("")
    // 显示到多少条记在它所属的查询上，换分类、换关键字自然从第一页取
    private val query = filter.signal.combineWith(keyword).distinct
    private val shown = Var(Option.empty[((Filter, String), Int)])
    private def countOf(q: (Filter, String)): Int = shown.now().collect { case (`q`, n) => n }.getOrElse(PageSize)

    val sessions: Signal[Load[List[SessionSummary]]] =
      query.flatMapSwitch { q =>
        val more = shown.signal.updates.collect { case Some((`q`, _)) => () }
        Remote.following(SessionsApi.list, more)(fetch(agent, q._1, q._2, countOf(q)))
      }

    def controls: Seq[HtmlElement] = Seq(
      Fields.segmented("会话分类", filter.signal, filter.set, Filter.values.toList),
      Fields.search("搜索会话", text, "搜索标题或消息内容")
    )

    def emptyHint(data: Signal[List[SessionSummary]]): Modifier[HtmlElement] =
      child.maybe <-- data.combineWith(keyword).map((l, k) => Option.when(l.isEmpty)(Ui.emptyHint(if k.isEmpty then "没有会话" else "没有匹配的会话")))

    def moreButton(data: Signal[List[SessionSummary]]): Modifier[HtmlElement] =
      child.maybe <-- data.combineWith(query).map((l, f, k) =>
        val q = (f, k)
        Option.when(l.nonEmpty && l.size >= countOf(q))(Ui.btn(Variant.Secondary)("显示更多", onClick --> (_ => shown.set(Some(q -> (countOf(q) + PageSize))))))
      )

  private def stateCard(w: WorkState): String = w match
    case WorkState.Running => "border-l-4 border-accent bg-accent/5"
    case WorkState.Waiting => "border-l-4 border-accent/40"
    case WorkState.Idle    => ""

  /** 右侧现在打开的（换左列时保留）。 */
  private def paneNow(l: Router.Location): Option[SessionPane] = l.route.collect { case Route.Sessions(_, p) => p }.flatten

  /** 一张会话卡片；`withAgent` 时（置顶区、搜索结果）带上 agent 名与它现在配置的模型；会话指定了模型的显示指定的。
    * `list`：点开后左列显示的 agent 列表。
    */
  private def card(id: SessionId, s: Signal[SessionSummary], withAgent: Boolean, list: Option[AgentId]): HtmlElement =
    Ui.linkCard(Route.session(id, list).url, Router.location.map(l => paneNow(l).contains(SessionPane.Open(id))))(
      cls <-- s.map(x => stateCard(x.state)),
      div(
        cls := "card__content flex flex-row items-center gap-3",
        div(
          cls := "min-w-0 flex-1",
          div(
            cls := "flex items-center gap-2 font-medium",
            child.maybe <-- s.map(x =>
              x.state match
                case WorkState.Running => Some(Ui.spinner("spinner--sm spinner--accent"))
                case WorkState.Waiting => Some(span(aria.label := "等待中", Icon("Hourglass", "size-4 shrink-0 text-muted")))
                case WorkState.Idle    => None
            ),
            child.maybe <-- s.map(x => Option.when(x.unread)(span(cls := "size-2 shrink-0 rounded-full bg-accent", aria.label := "未读"))),
            span(cls := "truncate", child.text <-- s.map(_.title))
          ),
          div(
            cls := "mt-1 flex flex-wrap gap-1.5",
            children <-- s.map { x =>
              (Option.when(withAgent)(x.agentName).toList ++ List(originTag(x.origin.kind)))
                .map(t => Ui.chip(t, look = ChipLook.Secondary)()) ++
                Option.when(withAgent || x.model.isDefined)(ModelTag.of(x)).toList ++
                (x.state match
                  case WorkState.Running => List(Ui.chip("运行中", Tone.Accent)())
                  case WorkState.Waiting => List(Ui.chip("等待中")())
                  case WorkState.Idle    => Nil
                )
            }
          )
        ),
        span(cls := "shrink-0 text-xs text-muted", child.text <-- s.map(x => Format.relative(x.updatedAt)))
      )
    )

  private def cards(data: Signal[List[SessionSummary]], withAgent: Boolean, list: Option[AgentId]): HtmlElement =
    div(cls := "flex flex-col gap-2", children <-- data.splitSeq(_.id)(s => card(s.now().id, s, withAgent, list)))

  /** 网格里的一格：头像加角标（运行中转圈、等待中黄点、未读红色数字），下面是名字。点开换成它的会话列表，右侧打开的保留。 */
  private def tile(id: AgentId, t: Signal[AgentTile]): HtmlElement =
    val target = Router.location.map(l => Route.Sessions(Some(id), paneNow(l)).url)
    a(
      href <-- target,
      onClick.filter(e => !(e.metaKey || e.ctrlKey || e.shiftKey || e.button != 0)).preventDefault(_.sample(target)) --> (url => Router.go(url)),
      cls := "flex min-w-0 flex-col items-center gap-1 rounded-lg p-2 transition-colors hover:bg-surface-hover",
      cls <-- t.map(x => if x.agent.state == AgentState.Archived then "opacity-60" else ""),
      title <-- t.map(x => x.agent.description.fold(x.agent.name.value)(d => s"${x.agent.name.value}：$d")),
      span(
        cls := "relative",
        AgentAvatar(t.map(_.agent), "size-12 text-lg"),
        child.maybe <-- t.map(_.work).distinct.map {
          case WorkState.Running =>
            Some(span(cls := "absolute -right-1 -bottom-1 flex rounded-full bg-surface p-0.5", aria.label := "工作中", Ui.spinner("spinner--sm spinner--accent")))
          case WorkState.Waiting =>
            Some(span(cls := "absolute right-0 bottom-0 size-3 rounded-full bg-warning ring-2 ring-surface", aria.label := "等待中"))
          case WorkState.Idle => None
        },
        child.maybe <-- t.map(_.unread).distinct.map(n =>
          Option.when(n > 0)(
            span(
              cls := "absolute -top-1 -right-1 min-w-5 rounded-full bg-danger px-1 text-center text-[11px] leading-5 font-medium text-danger-foreground ring-2 ring-surface",
              aria.label := s"$n 条未读",
              if n > 99 then "99+" else n.toString
            )
          )
        )
      ),
      span(cls := "w-full truncate text-center text-xs", child.text <-- t.map(_.agent.name.value))
    )

  /** 没选 agent：进行中的会话置顶，下面是头像网格；搜索时不显示网格，直接列出各 agent 匹配的会话。 */
  private def grid(): HtmlElement =
    val l = Listing(None)
    Ui.page("会话")(
      l.controls,
      Ui.loading(l.sessions) { data =>
        div(
          cls := "flex flex-col gap-4",
          child <-- l.keyword.map(_.nonEmpty).distinct.map {
            case true => div(cls := "flex flex-col gap-4", l.emptyHint(data), cards(data, withAgent = true, None), l.moreButton(data))
            case false =>
              val active = data.map(Model.active)
              div(
                cls := "flex flex-col gap-4",
                child.maybe <-- active.map(as =>
                  Option.when(as.nonEmpty)(
                    sectionTag(
                      cls := "flex flex-col gap-2",
                      div(cls := "flex items-center gap-2 text-sm font-semibold text-accent", Ui.spinner("spinner--sm spinner--current"), span("进行中"), span(cls := "font-normal", as.size.toString)),
                      cards(active, withAgent = true, None)
                    )
                  )
                ),
                div(
                  cls := "grid grid-cols-[repeat(auto-fill,minmax(4.5rem,1fr))] gap-1",
                  children <-- data.combineWith(AgentsData.list).map((ss, as) => tiles(as, ss)).splitSeq(_.agent.id)(t => tile(t.now().agent.id, t))
                )
              )
          }
        )
      }
    )

  /** 选了 agent：它的会话列表；返回回到网格（右侧打开的保留）。 */
  private def agentSessions(id: AgentId): HtmlElement =
    val l     = Listing(Some(id))
    val agent = AgentsData.list.map(_.find(_.id == id))
    Ui.page(
      title = span(
        cls := "flex min-w-0 items-center gap-2",
        child.maybe <-- agent.splitOption(a => AgentAvatar(a, "size-7 text-sm")),
        span(cls := "truncate", child.text <-- agent.map(_.fold(id.value)(_.name.value)))
      ),
      backTo = Some(() => Route.Sessions(None, paneNow(Router.now))),
      actions = Ui.iconBtn("MessageSquarePlus", "和它开新会话")(onClick --> (_ => Router.go(Route.newSession(Some(id)))))
    )(
      l.controls,
      Ui.loading(l.sessions) { data =>
        div(cls := "flex flex-col gap-2", l.emptyHint(data), cards(data, withAgent = false, Some(id)), l.moreButton(data))
      }
    )

  /** @param agent 左列打开的 agent（地址 `?agent=`）；没有是头像网格 */
  def view(agent: Signal[Option[AgentId]]): HtmlElement =
    div(cls := "h-full", child <-- agent.map {
      case None     => grid()
      case Some(id) => agentSessions(id)
    })
