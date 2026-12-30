package muliao.sessions

import muliao.contract.FileId
import muliao.platform.AppError
import muliao.platform.db.Database
import muliao.sessions.store.{Repo, UploadRow}
import zio.*

import java.io.{ByteArrayInputStream, InputStream}
import java.nio.file.{Files as JFiles, NoSuchFileException, Path, StandardCopyOption}
import java.security.{DigestInputStream, MessageDigest}
import scala.util.Using

/** 附件存储：内容按 sha256 存一份（`<files>/<前两位>/<sha256>`），上传记录各一条。附件与会话独立，删会话不删附件。
  * 一个附件多大以内由这里的 `upload_max_bytes` 一处决定（HTTP 层的请求体上限也由它得出）。
  */
trait Files:
  /** 存一段内容，返回 sha256（已有就不再写）。 */
  def put(content: Files.Content): IO[AppError, String]
  def read(sha256: String): IO[AppError, Chunk[Byte]]
  def path(sha256: String): Path

  /** 上传一个文件：存内容、记一条上传记录。 */
  def upload(name: String, mediaType: String, content: Files.Content): IO[AppError, UploadRow]
  def find(ids: List[FileId]): IO[AppError, List[UploadRow]]

  /** 查这些编号的上传记录，查不到的不在结果里（显示旧记录用：缺一个不该让整页失败）。 */
  def lookup(ids: List[FileId]): IO[AppError, Map[FileId, UploadRow]]

object Files:
  /** 要存进附件库的内容：内存里的一段字节（界面上传、工具结果里的图片），或本机的一个文件（agent 发工作目录里的文件，边读边存，不整份进内存）。 */
  enum Content:
    case Bytes(bytes: Chunk[Byte])
    case File(path: Path)

  val layer: URLayer[SessionPaths & Database & SessionSettings, Files] = ZLayer.derive[Live]

  /** 给模型看的一行附件说明（名字、类型、大小、本机位置；会话来信与 issue_show 共用）。 */
  def describe(u: UploadRow, at: Path): String = s"[附件 ${u.name}（${u.mediaType}，${u.size} 字节）：$at]"

  private def hex(digest: Array[Byte]): String = digest.map(b => f"${b & 0xff}%02x").mkString

  /** 存进库里的一份内容：sha256 与字节数。 */
  private final case class Stored(sha256: String, size: Long)

  /** 超过上限：复制途中数到就停，不先信 `Files.size`（复制时文件还可能在长）。 */
  private final class TooLarge extends Exception(null, null, false, false)

  final case class Live(paths: SessionPaths, db: Database, settings: SessionSettings) extends Files:
    def path(sha: String): Path = paths.files.resolve(sha.take(2)).resolve(sha)

    private def human(n: Long): String = if n % (1L << 20) == 0 then s"${n >> 20} MB" else s"$n 字节"

    private def open(content: Content): InputStream = content match
      case Content.Bytes(b) => ByteArrayInputStream(b.toArray)
      case Content.File(p)  => JFiles.newInputStream(p)

    /** 边复制到附件目录里的临时文件边算 sha256、数字节，超过上限即停；再按 sha256 落位（已有同样内容就丢掉临时文件）。 */
    private def ingest(content: Content): IO[AppError, Stored] =
      ZIO
        .attemptBlocking {
          JFiles.createDirectories(paths.files)
          val tmp = JFiles.createTempFile(paths.files, ".up-", ".tmp")
          try
            val digest = MessageDigest.getInstance("SHA-256")
            val size = Using.resources(DigestInputStream(open(content), digest), JFiles.newOutputStream(tmp)) { (in, out) =>
              val buf = new Array[Byte](1 << 16)
              Iterator.continually(in.read(buf)).takeWhile(_ >= 0).foldLeft(0L) { (sum, n) =>
                if sum + n > settings.uploadMaxBytes then throw TooLarge()
                out.write(buf, 0, n)
                sum + n
              }
            }
            val sha = hex(digest.digest())
            val p   = path(sha)
            if !JFiles.exists(p) then
              JFiles.createDirectories(p.getParent)
              JFiles.move(tmp, p, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING): Unit
            Stored(sha, size)
          finally JFiles.deleteIfExists(tmp): Unit
        }
        .mapError {
          case _: TooLarge             => AppError.invalid(s"文件太大：附件最多 ${human(settings.uploadMaxBytes)}（配置 sessions.upload_max_bytes）")
          case e: NoSuchFileException => AppError.notFound(s"${e.getFile} 不存在")
          case e                      => AppError.internal(s"存附件失败：${e.getMessage}", e)
        }

    def put(content: Content): IO[AppError, String] = ingest(content).map(_.sha256)

    def read(sha: String): IO[AppError, Chunk[Byte]] =
      ZIO
        .attemptBlocking(Chunk.fromArray(JFiles.readAllBytes(path(sha))))
        .mapError {
          case _: java.nio.file.NoSuchFileException => AppError.notFound(s"附件内容不存在：$sha")
          case e                                    => AppError.internal(s"读附件失败：${e.getMessage}", e)
        }

    def upload(name: String, mediaType: String, content: Content): IO[AppError, UploadRow] =
      for
        _   <- ZIO.when(name.isBlank)(ZIO.fail(AppError.invalid("文件名不能为空")))
        s   <- ingest(content)
        now <- Clock.currentTime(java.util.concurrent.TimeUnit.MILLISECONDS)
        row  = UploadRow(Ids.file, s.sha256, Path.of(name).getFileName.toString, mediaType, s.size, now)
        _   <- db.write(Repo.insertUpload(row))
      yield row

    def lookup(ids: List[FileId]): IO[AppError, Map[FileId, UploadRow]] =
      if ids.isEmpty then ZIO.succeed(Map.empty)
      else db.read(Repo.uploadsOf(ids.distinct)).map(_.map(r => r.id -> r).toMap)

    def find(ids: List[FileId]): IO[AppError, List[UploadRow]] =
      lookup(ids).flatMap { found =>
        val missing = ids.filterNot(found.contains)
        if missing.isEmpty then ZIO.succeed(ids.map(found))
        else ZIO.fail(AppError.invalid(s"附件不存在：${missing.map(_.value).mkString("、")}（先上传再引用）"))
      }
