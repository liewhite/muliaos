package muliao.sessions

import muliao.sessions.store.UploadRow
import zio.test.*

/** 组模型请求时读哪些附件的内容。 */
object ModelViewSpec extends ZIOSpecDefault:
  private def up(sha: String, mediaType: String) = UploadRow(Ids.file, sha, "f", mediaType, 1L, 0L)

  def spec = suite("附件给模型看的样子")(
    test("只读图片、PDF 附件和工具结果图片的内容；视频、压缩包、模型文件只给说明、不读") {
      val uploads = List(up("png", "image/png"), up("pdf", "application/pdf"), up("mp4", "video/mp4"), up("zip", "application/zip"), up("glb", "model/gltf-binary"))
      assertTrue(
        ModelView.contentShas(uploads, List("shot", "png")) == List("png", "pdf", "shot"),
        ModelView.shownAs(up("x", "image/webp")).contains(ModelView.Inline.Image("image/webp")),
        ModelView.shownAs(up("x", "video/mp4")).isEmpty
      )
    }
  )
