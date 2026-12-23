package muliao.platform.server

import muliao.contract.{FileOut, Media, MediaKind}
import muliao.platform.AppError
import sttp.model.StatusCode
import zio.*

import java.io.RandomAccessFile
import java.net.URLEncoder
import java.nio.charset.StandardCharsets
import java.nio.file.{Files, NoSuchFileException, Path}

/** 把磁盘上的一个文件作为下载回应：能直接展示的（[[Media]]）给真实类型并内联，其余一律下载；带单段 `Range` 时只读那一段回 206。 */
object FileServe:
  /** 读开头几个字节（认文件头用）。 */
  def head(path: Path, n: Int): IO[AppError, Array[Byte]] =
    attempt(path)(scala.util.Using.resource(Files.newInputStream(path))(_.readNBytes(n)))

  def respond(path: Path, name: String, media: Option[Media], range: Option[String]): IO[AppError, FileOut] =
    attempt(path) {
      scala.util.Using.resource(RandomAccessFile(path.toFile, "r")) { f =>
        val size = f.length
        val (status, start, end, contentRange) = span(range, size) match
          case Some((s, e)) => (StatusCode.PartialContent, s, e, Some(s"bytes $s-$e/$size"))
          case None         => (StatusCode.Ok, 0L, size - 1, None)
        val bytes = new Array[Byte]((end - start + 1).toInt)
        f.seek(start)
        f.readFully(bytes)
        val encoded = URLEncoder.encode(name, StandardCharsets.UTF_8).replace("+", "%20")
        media match
          case Some(m) =>
            val csp = Option.unless(m.kind == MediaKind.Pdf)("sandbox")
            FileOut(status, m.mediaType, s"inline; filename*=UTF-8''$encoded", contentRange, csp, bytes)
          case None =>
            FileOut(status, "application/octet-stream", s"attachment; filename*=UTF-8''$encoded", contentRange, Some("sandbox"), bytes)
      }
    }

  /** 单段 `bytes=a-b`、`bytes=a-`、`bytes=-n` 落在文件里的 [起, 止]（含两端）；多段、写错、越界的返回空，按整份回（RFC 9110 允许忽略 Range）。 */
  def span(range: Option[String], size: Long): Option[(Long, Long)] =
    val Spec = """\s*bytes\s*=\s*(\d*)\s*-\s*(\d*)\s*""".r
    range.flatMap {
      case Spec("", b) => b.toLongOption.filter(n => n > 0 && size > 0).map(n => ((size - n).max(0L), size - 1))
      case Spec(a, "") => a.toLongOption.filter(_ < size).map(s => (s, size - 1))
      case Spec(a, b)  => for s <- a.toLongOption; e <- b.toLongOption if s <= e && s < size yield (s, e.min(size - 1))
      case _           => None
    }

  private def attempt[A](path: Path)(f: => A): IO[AppError, A] =
    ZIO.attemptBlocking(f).mapError {
      case _: NoSuchFileException => AppError.notFound(s"文件不存在：${path.getFileName}")
      case e                      => AppError.internal(s"读文件失败：${e.getMessage}", e)
    }
