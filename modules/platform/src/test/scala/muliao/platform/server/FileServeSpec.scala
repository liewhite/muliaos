package muliao.platform.server

import muliao.contract.{Media, MediaKind}
import sttp.model.StatusCode
import zio.*
import zio.test.*

import java.nio.file.Files

object FileServeSpec extends ZIOSpecDefault:
  def spec = suite("取文件的回应")(
    test("Range：单段的三种写法落在文件里；多段、写错、越界的按整份回") {
      def s(r: String) = FileServe.span(Some(r), 10).map(p => (p.start, p.end))
      assertTrue(
        s("bytes=2-5") == Some((2L, 5L)),
        s("bytes=2-") == Some((2L, 9L)),
        s("bytes=0-99") == Some((0L, 9L)),
        s("bytes=-3") == Some((7L, 9L)),
        s("bytes=-30") == Some((0L, 9L)),
        s("bytes=10-") == None,
        s("bytes=5-2") == None,
        s("bytes=0-1,4-5") == None,
        s("bytes=-0") == None,
        s("items=0-1") == None,
        FileServe.span(Some("bytes=-1"), 0) == None,
        FileServe.span(None, 10) == None,
        FileServe.span(Some("Bytes=0-"), 100L << 20).map(p => (p.start, p.end, p.total)) == Some((0L, FileServe.OpenEndedChunk - 1, 100L << 20))
      )
    },
    test("能直接展示的按类型或扩展名认（别名归一），能跑脚本的不认；文件头认图片") {
      assertTrue(
        Media.ofType("audio/x-m4a") == Some(Media("audio/mp4", MediaKind.Audio)),
        Media.ofType("video/mp4; codecs=avc1") == Some(Media("video/mp4", MediaKind.Video)),
        Media.ofType("image/svg+xml").isEmpty,
        Media.ofType("text/html").isEmpty,
        Media.of("application/octet-stream", "录音.MP3") == Some(Media("audio/mpeg", MediaKind.Audio)),
        Media.ofName("a.svg").isEmpty,
        Media.ofName(".pdf").isEmpty,
        Media.ofName("x.pdf").map(_.kind) == Some(MediaKind.Pdf),
        Media.sniff(Array(0x89, 0x50, 0x4e, 0x47, 1).map(_.toByte)).map(_.mediaType) == Some("image/png"),
        Media.sniff("RIFF0000WEBP".getBytes).map(_.mediaType) == Some("image/webp"),
        Media.sniff("RIFF0000WAVE".getBytes).isEmpty
      )
    },
    test("只读要的那一段；能展示的内联（PDF 不加沙箱），其余下载") {
      for
        dir  <- ZIO.attemptBlocking(Files.createTempDirectory("fileserve"))
        p     = dir.resolve("f")
        _    <- ZIO.attemptBlocking(Files.write(p, "0123456789".getBytes))
        part <- FileServe.respond(p, "片段.mp4", Media.ofName("片段.mp4"), Some("bytes=3-4"))
        all  <- FileServe.respond(p, "a.bin", None, None)
        pdf  <- FileServe.respond(p, "a.pdf", Media.ofName("a.pdf"), None)
        gone <- FileServe.respond(dir.resolve("nope"), "x", None, None).either
      yield assertTrue(
        part.status == StatusCode.PartialContent,
        String(part.bytes) == "34",
        part.contentRange == Some("bytes 3-4/10"),
        part.contentType == "video/mp4",
        part.disposition == "inline; filename*=UTF-8''%E7%89%87%E6%AE%B5.mp4",
        part.csp == Some("sandbox"),
        all.status == StatusCode.Ok,
        String(all.bytes) == "0123456789",
        all.contentType == "application/octet-stream",
        all.disposition.startsWith("attachment"),
        all.contentRange.isEmpty,
        pdf.csp.isEmpty,
        gone.isLeft
      )
    }
  )
