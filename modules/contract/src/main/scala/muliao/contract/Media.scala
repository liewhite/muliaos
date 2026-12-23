package muliao.contract

import sttp.model.StatusCode
import sttp.tapir.*

/** 界面能直接展示的媒体种类：图片内联显示，视频、音频就地播放，PDF 交给浏览器自带的查看器。 */
enum MediaKind:
  case Image, Video, Audio, Pdf

/** 能直接展示的一种文件：回应用的媒体类型与种类。不在表里的（含 SVG、HTML 等能跑脚本的）一律只给下载。 */
final case class Media(mediaType: String, kind: MediaKind)

object Media:
  private final case class Format(mediaType: String, kind: MediaKind, exts: List[String], aliases: List[String] = Nil)

  private val formats = List(
    Format("image/png", MediaKind.Image, List("png")),
    Format("image/jpeg", MediaKind.Image, List("jpg", "jpeg")),
    Format("image/gif", MediaKind.Image, List("gif")),
    Format("image/webp", MediaKind.Image, List("webp")),
    Format("video/mp4", MediaKind.Video, List("mp4", "m4v"), List("video/x-m4v")),
    Format("video/webm", MediaKind.Video, List("webm")),
    Format("video/quicktime", MediaKind.Video, List("mov")),
    Format("audio/mpeg", MediaKind.Audio, List("mp3"), List("audio/mp3")),
    Format("audio/mp4", MediaKind.Audio, List("m4a"), List("audio/x-m4a", "audio/m4a")),
    Format("audio/aac", MediaKind.Audio, List("aac"), List("audio/x-aac")),
    Format("audio/wav", MediaKind.Audio, List("wav"), List("audio/x-wav", "audio/wave", "audio/vnd.wave")),
    Format("audio/ogg", MediaKind.Audio, List("ogg", "oga", "opus"), List("audio/opus")),
    Format("audio/webm", MediaKind.Audio, Nil),
    Format("audio/flac", MediaKind.Audio, List("flac"), List("audio/x-flac")),
    Format("application/pdf", MediaKind.Pdf, List("pdf"))
  )

  private val byType: Map[String, Media] =
    formats.flatMap(f => (f.mediaType :: f.aliases).map(_ -> Media(f.mediaType, f.kind))).toMap

  private val byExt: Map[String, Media] =
    formats.flatMap(f => f.exts.map(_ -> Media(f.mediaType, f.kind))).toMap

  /** 按媒体类型认（忽略大小写与 `; codecs=…` 之类参数）。 */
  def ofType(mediaType: String): Option[Media] =
    byType.get(mediaType.takeWhile(_ != ';').trim.toLowerCase)

  /** 按文件扩展名认。 */
  def ofName(name: String): Option[Media] =
    name.lastIndexOf('.') match
      case i if i > 0 => byExt.get(name.substring(i + 1).toLowerCase)
      case _          => None

  /** [[sniff]] 要看开头多少字节。 */
  val SniffBytes = 12

  /** 按文件头认常见图片（PNG、JPEG、GIF、WebP）：没有文件名可看时用（工具结果里的图片、发给模型的图片）。 */
  def sniff(b: Array[Byte]): Option[Media] =
    def starts(sig: Int*)  = b.length >= sig.size && sig.zipWithIndex.forall((x, i) => (b(i) & 0xff) == x)
    def image(t: String)   = Some(Media(t, MediaKind.Image))
    def ascii(from: Int, to: Int) = String(b.slice(from, to).map(_.toChar))
    if starts(0x89, 0x50, 0x4e, 0x47) then image("image/png")
    else if starts(0xff, 0xd8, 0xff) then image("image/jpeg")
    else if starts(0x47, 0x49, 0x46, 0x38) then image("image/gif")
    else if starts(0x52, 0x49, 0x46, 0x46) && b.length >= 12 && ascii(8, 12) == "WEBP" then image("image/webp")
    else None

  /** 记下的媒体类型认不出（浏览器没给、给了别名以外的写法）时按文件名认。 */
  def of(mediaType: String, name: String): Option[Media] = ofType(mediaType).orElse(ofName(name))

/** 取文件接口的回应（会话附件、工具结果里的图片、工作目录与 skill 目录里的文件共用）。
  * 能直接展示的给真实类型并内联，其余一律 `application/octet-stream` 下载；带 `Range` 请求时回 206 只给那一段（视频拖进度、iPhone 播放要用）。
  * `csp`：一律 `sandbox`，PDF 除外（Safari 把 PDF 当插件显示，沙箱会挡掉插件；Chrome 实测不受影响）。
  */
final case class FileOut(status: StatusCode, contentType: String, disposition: String, contentRange: Option[String], csp: Option[String], bytes: Array[Byte])

object FileOut:
  /** 请求里的 `Range` 头。 */
  val range: EndpointInput[Option[String]] = header[Option[String]]("Range")

  /** 回应的形状；内容一律不让浏览器嗅探类型。 */
  val output: EndpointOutput[FileOut] =
    statusCode
      .and(header[String]("Content-Type"))
      .and(header[String]("Content-Disposition"))
      .and(header[Option[String]]("Content-Range"))
      .and(header[Option[String]]("Content-Security-Policy"))
      .and(byteArrayBody)
      .mapTo[FileOut]
      .and(header("X-Content-Type-Options", "nosniff"))
      .and(header("Accept-Ranges", "bytes"))
