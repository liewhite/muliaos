package muliao.sessions

import muliao.platform.AppError
import muliao.platform.db.Database
import zio.*
import zio.test.*

import java.nio.file.{Files as JFiles, Path}
import java.security.MessageDigest
import scala.jdk.CollectionConverters.*

/** 附件库：从本机文件边读边存、上限只在这里判、临时文件不留。 */
object FilesSpec extends ZIOSpecDefault:

  private def withFiles[E, A](max: Long)(f: (Files, Path) => IO[E, A]): IO[E, A] =
    val base = JFiles.createTempDirectory("muliao-files")
    val dir  = base.resolve("files")
    ZIO.scoped(
      Database
        .layer(Database.Settings(base.resolve("t.db")), List(muliao.resources.Module.migrations, Module.migrations))
        .build
        .orDie
        .flatMap(env => f(Files.Live(SessionPaths(dir), env.get[Database], SessionSettings(uploadMaxBytes = max)), dir))
    )

  private def sha(b: Array[Byte]): String = MessageDigest.getInstance("SHA-256").digest(b).map(x => f"${x & 0xff}%02x").mkString

  /** 附件目录里留下的全部文件（含临时文件）。 */
  private def stored(dir: Path): List[Path] =
    if !JFiles.exists(dir) then Nil else JFiles.walk(dir).iterator.asScala.filter(JFiles.isRegularFile(_)).toList

  private def write(bytes: Array[Byte]): Path =
    val p = JFiles.createTempFile("attach-", ".bin")
    JFiles.write(p, bytes)

  def spec = suite("附件库")(
    test("从文件存：内容、大小、sha256 对；同样内容只存一份；不留临时文件") {
      val bytes = Array.tabulate[Byte](200_000)(i => (i % 251).toByte)
      val src   = write(bytes)
      withFiles(1_000_000) { (fs, dir) =>
        for
          a <- fs.upload("clip.mp4", "video/mp4", Files.Content.File(src))
          b <- fs.upload("again.mp4", "video/mp4", Files.Content.Bytes(Chunk.fromArray(bytes)))
        yield assertTrue(
          a.size == 200_000L,
          a.sha256 == sha(bytes),
          b.sha256 == a.sha256,
          a.id != b.id,
          JFiles.readAllBytes(fs.path(a.sha256)).sameElements(bytes),
          stored(dir) == List(fs.path(a.sha256))
        )
      }
    },
    test("上限一处判：正好等于上限能存，多一个字节拒绝（文件与内存字节都一样），不留临时文件") {
      val at   = write(Array.fill[Byte](100)(1))
      val over = write(Array.fill[Byte](101)(2))
      withFiles(100) { (fs, dir) =>
        for
          ok    <- fs.upload("ok.bin", "application/octet-stream", Files.Content.File(at))
          big   <- fs.upload("big.bin", "application/octet-stream", Files.Content.File(over)).flip
          inMem <- fs.put(Files.Content.Bytes(Chunk.fill(101)(3.toByte))).flip
        yield assertTrue(
          ok.size == 100L,
          big == AppError.invalid("文件太大：附件最多 100 字节（配置 sessions.upload_max_bytes）"),
          inMem == big,
          stored(dir) == List(fs.path(ok.sha256))
        )
      }
    },
    test("文件不存在：报不存在") {
      val gone = JFiles.createTempDirectory("attach-gone").resolve("nope.zip")
      withFiles(100)((fs, _) => fs.upload("nope.zip", "application/zip", Files.Content.File(gone)).flip)
        .map(e => assertTrue(e == AppError.notFound(s"$gone 不存在")))
    }
  )
