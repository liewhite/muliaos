package muliao.web.ui

import com.raquo.laminar.api.L.*
import muliao.contract.{AgentSummary, ResourcesApi}
import muliao.web.core.*

/** agent 头像：放了头像文件（资源目录 `<agent>/avatar.*`）的显示图片；没放或图片坏了，显示名字首字，底色是这个 agent 的颜色。 */
object AgentAvatar:
  /** 名字的第一个字（按码点取，emoji 不被截半；拉丁字母转大写）。 */
  def initial(name: String): String =
    if name.isEmpty then "?" else String(Character.toChars(name.codePointAt(0))).toUpperCase

  /** @param sizeCls 尺寸与字号（如 `size-12 text-lg`） */
  def apply(agent: Signal[AgentSummary], sizeCls: String): HtmlElement =
    val hue = agent.combineWith(AgentsData.list).map((a, all) => AgentColor.hue(all, a.id)).distinct
    span(
      cls := s"owner-color relative inline-flex shrink-0 items-center justify-center overflow-hidden rounded-full bg-(--owner-bg) font-semibold text-(--owner-fg) select-none $sizeCls",
      styleAttr <-- hue.map(_.fold("")(AgentColor.style)),
      aria.hidden := true,
      child.text <-- agent.map(a => initial(a.name.value)),
      // 地址带着头像版本：文件一换地址就变，浏览器重新取；取不到（文件坏了）就藏起图片露出首字
      child.maybe <-- agent.map(a => a.avatar.map(v => Http.href(ResourcesApi.agentAvatar)((a.id, Some(v))))).distinct.map(_.map { url =>
        img(
          src := url,
          alt := "",
          cls := "absolute inset-0 size-full object-cover",
          inContext(el => onError --> (_ => el.ref.style.display = "none"))
        )
      })
    )
