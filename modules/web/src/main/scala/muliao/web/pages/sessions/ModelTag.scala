package muliao.web.pages.sessions

import com.raquo.laminar.api.L.*
import muliao.contract.*
import muliao.web.core.*
import muliao.web.ui.*

/** 会话用的模型的小标签：建会话时指定的用强调色（之后不变）；没指定的是 agent 现在配置的模型，淡色显示。 */
object ModelTag:
  def of(s: SessionSummary): HtmlElement = s.model match
    case Some(m) => Ui.chip(Format.modelName(m), Tone.Accent)(cls := "shrink-0", title := s"建会话时指定的模型：$m")
    case None =>
      span(
        cls := "shrink-0 text-xs text-muted",
        title := "跟 agent 配置走",
        child.text <-- AgentsData.list.map(_.find(_.id == s.agent).flatMap(_.model).fold("")(Format.modelName))
      )
