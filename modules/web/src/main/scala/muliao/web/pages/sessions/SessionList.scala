package muliao.web.pages.sessions

import com.raquo.laminar.api.L.*
import muliao.contract.*
import muliao.web.core.*
import muliao.web.ui.*

import scala.concurrent.Future

import Http.ec
import Model.*

/** 会话列表（首页左列），像 Telegram 的文件夹栏：最左一竖列是「全部」和各 agent 的头像（角标显示运行、等待、未读），
  * 右边是选中项的会话列表（全部来源，不分类）。
  */
object SessionList:
  /** 一页的会话数（服务端上限 200）。 */
  private val PageSize = 200

  /** 选中的 agent（编号；空是「全部」）跨刷新记住（不放地址：宽屏分屏时右侧切会话会换掉地址；会话页的各种链接也不用带着它）。 */
  private val opened = Stored.text("muliao.sessions.agent", "")

  /** 取够 `count` 条：第一页之后按游标接着取。 */
  private def fetch(agent: Option[AgentId], keyword: String, count: Int): Future[List[SessionSummary]] =
    def loop(before: Option[Long], acc: List[SessionSummary]): Future[List[SessionSummary]] =
      Http
        .call(SessionsApi.list)(SessionQuery(agent, Nil, Option(keyword).filter(_.nonEmpty), before, Some(PageSize)))
        .flatMap { page =>
          val all = acc ++ page.items.filterNot(s => acc.exists(_.id == s.id))
          page.next match
            case Some(n) if all.size < count => loop(Some(n), all)
            case _                           => Future.successful(all)
        }
    loop(None, Nil)

  /** 一个列表的会话：随搜索框（输入停下 300ms 后搜标题与消息全文）取，满了在底下给「显示更多」。 */
  private final class Listing(agent: Option[AgentId]):
    val text    = Var("")
    val keyword = text.signal.updates.debounce(300).map(_.trim).toSignal("").distinct
    // 显示到多少条记在它所属的关键字上，换关键字自然从第一页取
    private val shown = Var(Option.empty[(String, Int)])
    private def countOf(k: String): Int = shown.now().collect { case (`k`, n) => n }.getOrElse(PageSize)

    val sessions: Signal[Load[List[SessionSummary]]] =
      keyword.flatMapSwitch { k =>
        val more = shown.signal.updates.collect { case Some((`k`, _)) => () }
        Remote.following(SessionsApi.list, more)(fetch(agent, k, countOf(k)))
      }

    def search: HtmlElement = Fields.search("搜索会话", text, "搜索标题或消息内容")

    def emptyHint(data: Signal[List[SessionSummary]]): Modifier[HtmlElement] =
      child.maybe <-- data.combineWith(keyword).map((l, k) => Option.when(l.isEmpty)(Ui.emptyHint(if k.isEmpty then "没有会话" else "没有匹配的会话")))

    def moreButton(data: Signal[List[SessionSummary]]): Modifier[HtmlElement] =
      child.maybe <-- data.combineWith(keyword).map((l, k) =>
        Option.when(l.nonEmpty && l.size >= countOf(k))(Ui.btn(Variant.Secondary)("显示更多", onClick --> (_ => shown.set(Some(k -> (countOf(k) + PageSize))))))
      )

  private def stateCard(w: WorkState): String = w match
    case WorkState.Running => "border-l-4 border-accent bg-accent/5"
    case WorkState.Waiting => "border-l-4 border-accent/40"
    case WorkState.Idle    => ""

  /** 一张会话卡片；`withAgent` 时（「全部」列表）带上 agent 名与它现在配置的模型；会话指定了模型的显示指定的。 */
  private def card(id: SessionId, s: Signal[SessionSummary], withAgent: Boolean): HtmlElement =
    Ui.linkCard(Route.session(id).url, Router.location.map(_.route.contains(Route.session(id))))(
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

  private def cards(data: Signal[List[SessionSummary]], withAgent: Boolean): HtmlElement =
    div(cls := "flex flex-col gap-2", children <-- data.splitSeq(_.id)(s => card(s.now().id, s, withAgent)))

  /** 竖栏的一项：选中时底色高亮。 */
  private def railItem(selected: Signal[Boolean], label: Signal[String], pick: () => Unit)(icon: Modifier[HtmlElement]*): HtmlElement =
    button(
      tpe := "button",
      onClick --> (_ => pick()),
      aria.pressed <-- selected.map(_.toString),
      cls := "flex w-full min-w-0 flex-col items-center gap-1 rounded-lg px-1 py-2 transition-colors",
      cls <-- selected.map(on => if on then "bg-accent/10 text-accent" else "hover:bg-surface-hover"),
      span(cls := "relative", icon),
      span(cls := "w-full truncate text-center text-[11px] leading-tight", child.text <-- label)
    )

  /** agent 头像加角标：运行中转圈、等待中黄点、未读红色数字。 */
  private def badged(t: Signal[AgentTile]): Seq[Modifier[HtmlElement]] = Seq(
    AgentAvatar(t.map(_.agent), "size-11 text-base"),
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
          cls := "absolute -top-1 -right-1.5 min-w-5 rounded-full bg-danger px-1 text-center text-[11px] leading-5 font-medium text-danger-foreground ring-2 ring-surface",
          aria.label := s"$n 条未读",
          if n > 99 then "99+" else n.toString
        )
      )
    )
  )

  /** 最左的竖栏：「全部」加各 agent。角标按全部会话的最近一页统计；要注意的 agent 排在前面，其余按最近活动。 */
  private def rail(): HtmlElement =
    val sessions = Remote.following(SessionsApi.list)(fetch(None, "", PageSize)).map(_.data.getOrElse(Nil))
    val chosen   = opened.signal
    navTag(
      aria.label := "按 agent 看会话",
      cls := "flex w-[4.5rem] shrink-0 flex-col gap-1 overflow-y-auto border-r border-separator bg-surface px-1 pt-[calc(env(safe-area-inset-top)+0.5rem)] pb-2",
      railItem(chosen.map(_.isEmpty), Val("全部"), () => opened.set(""))(
        span(cls := "flex size-11 items-center justify-center rounded-full bg-default", Icon("Inbox", "size-5"))
      ),
      children <-- sessions.combineWith(AgentsData.list).map((ss, as) => tiles(as, ss)).splitSeq(_.agent.id) { t =>
        val id = t.now().agent.id
        railItem(chosen.map(_ == id.value), t.map(_.agent.name.value), () => opened.set(id.value))(
          title <-- t.map(x => x.agent.description.fold(x.agent.name.value)(d => s"${x.agent.name.value}：$d")),
          cls <-- t.map(x => if x.agent.state == AgentState.Archived then "opacity-60" else ""),
          badged(t)
        )
      }
    )

  /** 选中项的会话列表：「全部」时卡片带 agent 名；选了 agent 时标题是它的头像和名字，右上可和它开新会话。 */
  private def sessionsOf(agent: Option[AgentId]): HtmlElement =
    val l    = Listing(agent)
    val info = AgentsData.list.map(as => agent.flatMap(id => as.find(_.id == id)))
    Ui.page(
      title = agent match
        case None => span("会话")
        case Some(id) =>
          span(
            cls := "flex min-w-0 items-center gap-2",
            child.maybe <-- info.splitOption(a => AgentAvatar(a, "size-7 text-sm")),
            span(cls := "truncate", child.text <-- info.map(_.fold(id.value)(_.name.value)))
          )
      ,
      actions = agent.map(id => Ui.iconBtn("MessageSquarePlus", "和它开新会话")(onClick --> (_ => Router.go(Route.newSession(Some(id)))))).toSeq
    )(
      l.search,
      Ui.loading(l.sessions) { data =>
        div(cls := "flex flex-col gap-2", l.emptyHint(data), cards(data, withAgent = agent.isEmpty), l.moreButton(data))
      }
    )

  def view(): HtmlElement =
    div(
      cls := "flex h-full min-w-0",
      rail(),
      div(cls := "h-full min-w-0 flex-1", child <-- opened.signal.map(v => AgentId.make(v).toOption).distinct.map(sessionsOf))
    )
