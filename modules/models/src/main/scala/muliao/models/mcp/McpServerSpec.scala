package muliao.models.mcp

import muliao.platform.AppError
import muliao.toolkit.{McpTransport, VaultRef}
import zio.*

/** @param name 名字，也是它的工具名前缀（`<name>_<工具名>`） */
final case class McpServerSpec(name: String, transport: McpTransport)

/** 使用者能用的 secret，由调用方按使用者的权限实现。 */
trait SecretLookup:
  /** 代入 `${vault:KEY}` 时取明文：不存在、无权使用、解不开都以领域错误失败。 */
  def reveal(key: String): IO[AppError, String]

  /** 现存的值的版本（不取明文、不等授权）：值一改就变，不存在或无权使用是 None。复用连接前据此判断用到的 secret 变没变。 */
  def revision(key: String): Option[Int]

/** 用到的 secret 明文（名字 → 值）：错误信息、工具结果、进程日志里出现就打码。值不出现在 toString 里。 */
final case class Revealed(values: Map[String, String]):
  override def toString: String = s"Revealed(${values.keys.mkString(",")})"
  def ++(o: Revealed): Revealed = Revealed(values ++ o.values)

object Revealed:
  val none: Revealed = Revealed(Map.empty)

/** 代入了 secret 的值，连同用到的明文。 */
final case class Filled[+A](value: A, revealed: Revealed)

/** `${vault:KEY}` 模板。 */
object VaultTemplate:
  /** 代入：换掉每个 `${vault:KEY}`，并交回用到的明文。 */
  def fill(text: String, lookup: SecretLookup): IO[AppError, Filled[String]] =
    ZIO.foreach(VaultRef.keys(text).toList)(k => lookup.reveal(k).map(k -> _)).map { pairs =>
      val values = pairs.toMap
      Filled(VaultRef.Pattern.replaceAllIn(text, m => java.util.regex.Matcher.quoteReplacement(values(m.group(1)))), Revealed(values))
    }

  /** 把整份连接方式里的模板都代入。 */
  def fill(t: McpTransport, lookup: SecretLookup): IO[AppError, Filled[McpTransport]] =
    Ref.make(Revealed.none).flatMap { used =>
      t.substitute(s => fill(s, lookup).flatMap(f => used.update(_ ++ f.revealed).as(f.value))).zipWith(used.get)(Filled(_, _))
    }
