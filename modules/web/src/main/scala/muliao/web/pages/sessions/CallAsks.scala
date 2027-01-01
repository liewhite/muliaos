package muliao.web.pages.sessions

import com.raquo.laminar.api.L.*
import muliao.contract.*
import muliao.web.core.*
import muliao.web.ui.*

import scala.concurrent.Future

import Http.ec

/** 会话里在等用户的调用做成待办卡片（[[Todo]]，#1097）：等批准的调用、ask_user 的提问、request_secret 的填写卡（#2803）。会话时间线与通知页「待你处理」共用；
  * `answer` 把答复交给这次调用（会话页经它的上下文，通知页直接调答复接口）。
  */
object CallAsks:
  def anchor(call: CallId): String = s"ask-${call.value}"

  /** 在等用户的这次调用的卡片：`ask` 是在等用户做什么，`since` 是从什么时候起。 */
  def card(c: CallView, ask: UserAsk, since: Long, place: Todo.Place, answer: AnswerIn => Future[Unit]): HtmlElement =
    ask match
      case UserAsk.Approval(summary) => approval(c, summary, since, place, answer)
      case UserAsk.Question(qs)      => question(c, qs, since, place, answer)
      case s: UserAsk.Secret         => secret(c, s, since, place, answer)

  /** 拒绝、始终允许（以后同样的调用不再问，设置页可撤销）、批准。 */
  private def approval(c: CallView, summary: String, since: Long, place: Todo.Place, answer: AnswerIn => Future[Unit]): HtmlElement =
    def decide(ok: Boolean, always: Boolean) = () => answer(AnswerIn.Decision(ok, always))
    Todo.card(
      Todo.Kind.Approval,
      place,
      Seq(span("要你批准"), span(cls := "font-mono text-muted", c.name)),
      Some(since),
      Seq(div(cls := "text-sm whitespace-pre-wrap", summary), ToolDetail.view(c)),
      List(
        Todo.Choice("拒绝", decide(false, false)),
        Todo.Choice("始终允许", decide(true, true), hint = Some("以后同样的调用不再问（设置页可撤销）")),
        Todo.Choice("批准", decide(true, false), primary = true)
      ),
      anchor = Some(anchor(c.id))
    )

  /** 单选或多选，每题都可以在「其他」里自己写；全部答完才能提交。 */
  private def question(c: CallView, qs: List[QuestionView], since: Long, place: Todo.Place, answer: AnswerIn => Future[Unit]): HtmlElement =
    final case class Draft(selected: List[String], other: String):
      def answered: Boolean = selected.nonEmpty || other.trim.nonEmpty
      def text: String       = (selected ++ Option(other.trim).filter(_.nonEmpty)).mkString("、")
    val drafts = Var(qs.map(_ => Draft(Nil, "")))
    def toggle(qi: Int, label: String): Unit = drafts.update(_.zipWithIndex.map { (d, i) =>
      if i != qi then d
      else
        val on = d.selected.contains(label)
        if qs(qi).multiSelect then d.copy(selected = if on then d.selected.filterNot(_ == label) else d.selected :+ label)
        else d.copy(selected = if on then Nil else List(label))
    })
    val form = qs.zipWithIndex.map { (q, qi) =>
      fieldSet(
        cls := "flex flex-col gap-2 text-sm",
        legend(
          cls := "mb-2 flex items-center gap-2",
          Ui.chip(q.header)(),
          span(cls := "font-medium", q.question),
          Option.when(q.multiSelect)(span(cls := "text-xs text-muted", "可多选"))
        ),
        q.options.map { o =>
          val on = drafts.signal.map(_(qi).selected.contains(o.label))
          button(
            tpe := "button",
            role := (if q.multiSelect then "checkbox" else "radio"),
            aria.checked <-- on.map(_.toString),
            onClick --> (_ => toggle(qi, o.label)),
            cls <-- on.map(x => "flex flex-col items-start rounded-xl border px-3 py-2 text-left " + (if x then "border-accent bg-accent-soft" else "border-separator hover:bg-surface-hover")),
            span(o.label),
            Option.when(o.description.nonEmpty)(span(cls := "text-xs text-muted", o.description))
          )
        },
        input(
          placeholder := "其他（自己写）",
          aria.label := s"${q.header}：其他",
          cls := "rounded-xl border border-separator bg-transparent px-3 py-2 outline-none focus:border-accent",
          controlled(value <-- drafts.signal.map(_(qi).other), onInput.mapToValue --> (v => drafts.update(ds => ds.updated(qi, ds(qi).copy(other = v)))))
        )
      )
    }
    val skip = place match
      case Todo.Place.InSession => Some(div(cls := "text-xs text-muted", "也可以不回答，直接在下面发消息。"))
      case _: Todo.Place.Away   => None
    Todo.card(
      Todo.Kind.Question,
      place,
      span("需要你回答"),
      Some(since),
      Seq[Modifier[HtmlElement]](form, skip),
      List(Todo.Choice("提交回答", () => answer(AnswerIn.Answers(drafts.now().map(_.text))), primary = true, enabled = drafts.signal.map(_.forall(_.answered)))),
      anchor = Some(anchor(c.id))
    )

  /** 填写卡的保存方式：服务端加密，或（HTTPS 域名地址上）passkey 加密。 */
  private enum Lock(val label: String) extends Shown.Self:
    case Server  extends Lock("服务端加密")
    case Passkey extends Lock("passkey 加密")

  /** 填写卡（#2803）：填值、选保存方式，保存后值经答复接口直接存进 vault，不进会话记录；也可以不提供。
    * passkey 加密要用已有的那把 passkey（页面上先拉到，点击后不再发请求：Safari 要求 WebAuthn 由点击直接触发）。
    */
  private def secret(c: CallView, s: UserAsk.Secret, since: Long, place: Todo.Place, answer: AnswerIn => Future[Unit]): HtmlElement =
    val text  = Var("")
    // 替换已有的 passkey secret 时默认仍用 passkey，免得顺手一点就降成服务端加密
    val lock  = Var[Lock](if s.existing.contains(SecretLock.Passkey) && Passkey.available then Lock.Passkey else Lock.Server)
    val creds = Var(List.empty[PasskeyCredential])
    def save(): Future[Unit] =
      val fill = lock.now() match
        case Lock.Server  => Future.successful(SecretFill.Server(text.now()))
        case Lock.Passkey => Passkey.sealFor(s.key, SecretShape.Opaque(s.scope), text.now(), creds.now()).map((box, _) => SecretFill.Passkey(box))
      fill.flatMap(f => answer(AnswerIn.Secret(f)))
    val replacing = s.existing.map {
      case SecretLock.Passkey if Passkey.available => " 已有同名的 secret（passkey 加密），保存就替换它的值；选服务端加密会不再受 passkey 保护。"
      case SecretLock.Passkey => " 已有同名的 secret（passkey 加密）：在这里保存会替换它的值并改成服务端加密；要保持 passkey 加密，在 HTTPS 的域名地址打开再填。"
      case SecretLock.Plain   => " 已有同名的 secret（明文保存），保存就替换它的值并改成加密保存。"
      case SecretLock.Server  => " 已有同名的 secret，保存就替换它的值。"
    }
    val scope = s.scope match
      case RevealScope.Shell   => "能注入任意命令（run_shell 等）"
      case RevealScope.Scripts => "只能经 skill 脚本（skill_run）和 MCP 配置用"
    Todo.card(
      Todo.Kind.Secret,
      place,
      Seq(span("要你填写 secret"), code(cls := "font-mono", s.key)),
      Some(since),
      Seq[Modifier[HtmlElement]](
        Option.when(Passkey.available)(Remote(VaultApi.vaultState)(()).map(_.data.map(_.credentials)) --> (_.foreach(creds.set))),
        div(cls := "text-sm whitespace-pre-wrap", s.description),
        Fields.text("值", text, inputType = "password", mono = true),
        Option.when(Passkey.available)(Fields.segmented("怎么保存", lock.signal, lock.set, Lock.values.toList, showLabel = true)),
        div(
          cls := "text-xs text-muted",
          s"值直接存进 vault（新建的归这个 agent），不进聊天记录、不发给模型；$scope。",
          replacing.map(span(cls := "text-warning", _))
        )
      ),
      List(
        Todo.Choice("不提供", () => answer(AnswerIn.Decision(false, false))),
        Todo.Choice("保存", () => save(), primary = true, enabled = text.signal.map(_.nonEmpty))
      ),
      anchor = Some(anchor(c.id))
    )
