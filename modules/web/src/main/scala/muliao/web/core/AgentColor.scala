package muliao.web.core

import muliao.contract.{AgentId, AgentSummary}

/** 每个 agent 的颜色（看板的负责项目、头像底色共用）：只给色相，亮度与彩度由 styles.css 的 owner-color 类按亮/暗主题定。 */
object AgentColor:
  /** 相邻两个 agent 的色相间隔：黄金角，每加一个 agent 都落在已有色相间较大的空隙里。 */
  private val GoldenAngle = 137.508

  /** 色相（0–360）：按 agent 的创建顺序（接口按创建时间列出）依次取黄金角，新建的 agent 不改已有颜色。
    * agent 已删除或列表还没加载时为 None（不着色）。
    */
  def hue(agents: List[AgentSummary], agent: AgentId): Option[Int] =
    Option(agents.indexWhere(_.id == agent)).filter(_ >= 0).map(rank => math.round((rank * GoldenAngle) % 360).toInt)

  /** 配合 owner-color 类（styles.css）得到 --owner-fg / --owner-bg。 */
  def style(hue: Int): String = s"--owner-hue: $hue"
