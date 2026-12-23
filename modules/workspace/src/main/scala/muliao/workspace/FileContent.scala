package muliao.workspace

import muliao.contract.Media
import zio.Chunk

import java.nio.charset.{CodingErrorAction, StandardCharsets}
import java.nio.ByteBuffer

/** 一个文件的内容按什么看。 */
enum FileContent:
  case Text(text: String)
  /** 常见图片（PNG、JPEG、GIF、WebP），按开头的字节认 */
  case Image(mediaType: String, bytes: Chunk[Byte])
  /** 其他二进制文件 */
  case Binary(size: Long)

object FileContent:
  /** 开头这么多字节里有 0 就当二进制。 */
  private val Probe = 8000

  def of(bytes: Array[Byte]): FileContent =
    imageType(bytes) match
      case Some(t) => Image(t, Chunk.fromArray(bytes))
      case None =>
        if bytes.iterator.take(Probe).contains(0.toByte) then Binary(bytes.length.toLong)
        else Text(decode(bytes))

  /** UTF-8 解码，坏字节换成替换字符（不因个别坏字节读不了整个文件）。 */
  def decode(bytes: Array[Byte]): String =
    StandardCharsets.UTF_8
      .newDecoder()
      .onMalformedInput(CodingErrorAction.REPLACE)
      .onUnmappableCharacter(CodingErrorAction.REPLACE)
      .decode(ByteBuffer.wrap(bytes))
      .toString

  /** 只认这几种图片（发给模型的只有它们）。 */
  def imageType(b: Array[Byte]): Option[String] = Media.sniff(b).map(_.mediaType)

  /** 分享的文件记下的媒体类型：文件头、能直接展示的扩展名，再按 JDK 的扩展名表猜。 */
  def mediaTypeOf(name: String, bytes: Array[Byte]): String =
    Media.sniff(bytes).orElse(Media.ofName(name)).map(_.mediaType)
      .orElse(Option(java.net.URLConnection.guessContentTypeFromName(name)))
      .getOrElse("application/octet-stream")
