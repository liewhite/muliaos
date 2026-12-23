package muliao.web.ui

import com.raquo.laminar.api.L.*

/** 视频、音频播放器：只预取时长等元数据，拖进度时浏览器按 Range 取那一段；iPhone 上就地播放不强制全屏。 */
object MediaPlayer:
  def video(url: String, classes: String): HtmlElement =
    videoTag(src := url, Ui.attr("controls") := "", Ui.attr("preload") := "metadata", Ui.attr("playsinline") := "", cls := classes)

  def audio(url: String, classes: String): HtmlElement =
    audioTag(src := url, Ui.attr("controls") := "", Ui.attr("preload") := "metadata", cls := classes)
