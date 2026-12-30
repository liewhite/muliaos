package muliao.toolkit

import zio.Chunk
import zio.json.*
import zio.json.ast.Json
import muliao.contract.choices
import zio.schema.{Schema, StandardType}
import zio.schema.annotation.{caseName, description, discriminatorName, fieldDefaultValue}
import zio.schema.codec.JsonCodec

/** 工具参数：从参数类型的 zio-schema 生成解码器、JSON Schema 与敏感字段表。 */
object ToolArgs:

  /** 解码参数。失败时按参数类型找出第一处问题（[[locate]]），只说哪个字段、什么问题、该是什么样的值，
    * 不回显参数值（以免把密钥带进会话记录）。
    */
  def decoder[A](schema: Schema[A]): Json => Either[String, A] =
    val d = JsonCodec.jsonDecoder(schema)
    json =>
      val args = unquote(schema, json)
      d.fromJsonAST(args).left.map(_ => describe(locate(schema, args, Nil)))

  /** 模型有时把整次调用的非字符串参数都写成 JSON 文本（`"secrets": "[\"K\"]"`、`"timeout": "120"`，#2544：
    * 经某些中转约 3% 的调用如此）。数字的 zio-json 自己认；这里把期望数组、对象、布尔的字段上能解析成那种值的文本换成解析结果，
    * 期望字符串或类型不明的字段原样不动。只递归进 Record 字段与数组元素；分支类型、Map 内部单个字段被写成文本的不处理（未见过）。
    */
  private def unquote(schema: Schema[?], json: Json): Json = (unwrapOptional(schema), json) match
    case (r: Schema.Record[?], Json.Obj(fs)) =>
      val bySchema = r.fields.map(f => f.name.toString -> f.schema).toMap
      Json.Obj(fs.map((k, v) => k -> bySchema.get(k).fold(v)(unquote(_, v))))
    case (s: Schema.Sequence[?, ?, ?], Json.Arr(xs)) => Json.Arr(xs.map(unquote(s.elementSchema, _)))
    case (s: Schema.Set[?], Json.Arr(xs))            => Json.Arr(xs.map(unquote(s.elementSchema, _)))
    case (expected, Json.Str(text)) =>
      Kind.of(expected)
        .flatMap(kind => text.fromJson[Json].toOption.filter(kind.accepts))
        .fold(json)(unquote(schema, _))
    case _ => json

  /** 参数里会被写成文本的非字符串值的种类。 */
  private enum Kind:
    case Array, Object, Bool
    def accepts(j: Json): Boolean = (this, j) match
      case (Array, _: Json.Arr) | (Object, _: Json.Obj) | (Bool, _: Json.Bool) => true
      case _                                                                  => false

  private object Kind:
    def of(s: Schema[?]): Option[Kind] = s match
      case _: Schema.Sequence[?, ?, ?] | _: Schema.Set[?]                   => Some(Kind.Array)
      case _: Schema.Record[?] | _: Schema.Map[?, ?] | Tagged(_, _)         => Some(Kind.Object)
      case Schema.Primitive(StandardType.BoolType, _)                       => Some(Kind.Bool)
      case _                                                                => None

  private def unwrapOptional(s: Schema[?]): Schema[?] = unwrap(s) match
    case o: Schema.Optional[?] => unwrapOptional(o.schema)
    case other                 => other

  /** 参数里的一处问题。 */
  private[toolkit] enum Problem:
    case Missing, Unknown, Duplicate
    /** 类型不对：该是什么（从 JSON Schema 写出）、收到的是哪种 JSON 值 */
    case Mismatch(expected: String, got: String)
    /** 类型对、取值不合格（枚举外的值、转换校验不过）：该是什么 */
    case Invalid(expected: String)

  /** 一处问题与它的位置（字段名与 `[下标]`，从外到里）。 */
  private[toolkit] final case class Issue(path: List[String], problem: Problem)

  /** 按参数类型走一遍解码失败的 JSON，找出第一处问题：先看里面（重复的键、缺的必填字段、各字段、多出的键），
    * 里面都没问题而这一层自己解码不了（类型不对、枚举外的值、转换校验不过）就是这一层。找不到时归到参数整体。
    */
  private[toolkit] def locate(schema: Schema[?], json: Json, path: List[String]): Issue =
    find(schema, json, path).getOrElse(here(schema, json, path))

  /** 问题就在这一层：JSON 的种类和 schema 的类型对得上就是取值不合格，否则是类型不对。 */
  private def here(schema: Schema[?], json: Json, path: List[String]): Issue =
    val js = jsonSchema(schema)
    val sameType = (field(js, "type"), json) match
      case (Some(Json.Str("string")), _: Json.Str)                       => true
      case (Some(Json.Str("integer" | "number")), _: Json.Num)          => true
      case (Some(Json.Str("boolean")), _: Json.Bool)                     => true
      case (Some(Json.Str("array")), _: Json.Arr)                        => true
      case (Some(Json.Str("object")), _: Json.Obj)                       => true
      case _                                                             => false
    Issue(path, if sameType then Problem.Invalid(shape(js)) else Problem.Mismatch(shape(js), kindOf(json)))

  private def field(j: Json, k: String): Option[Json] = j match
    case Json.Obj(fs) => fs.collectFirst { case (`k`, v) => v }
    case _            => None

  private def find(schema: Schema[?], json: Json, path: List[String]): Option[Issue] =
    val inner: Option[Issue] = (unwrap(schema), json) match
      case (_: Schema.Optional[?], Json.Null) => None
      case (o: Schema.Optional[?], j)         => find(o.schema, j, path)
      case (r: Schema.Record[?], Json.Obj(fs)) =>
        val byName = r.fields.map(f => f.name.toString -> f).toMap
        val keys   = fs.map(_._1)
        keys.diff(keys.distinct).headOption.map(k => Issue(path :+ k, Problem.Duplicate))
          .orElse(r.fields.find(f => !(f.optional || isOptional(f.schema)) && !keys.contains(f.name.toString)).map(f => Issue(path :+ f.name.toString, Problem.Missing)))
          .orElse(fs.iterator.flatMap((k, v) => byName.get(k).flatMap(f => find(f.schema, v, path :+ k))).nextOption())
          .orElse(keys.find(k => !byName.contains(k)).map(k => Issue(path :+ k, Problem.Unknown)))
      case (s: Schema.Sequence[?, ?, ?], Json.Arr(xs)) => element(s.elementSchema, xs, path)
      case (s: Schema.Set[?], Json.Arr(xs))            => element(s.elementSchema, xs, path)
      case (m: Schema.Map[?, ?], Json.Obj(fs))         => fs.iterator.flatMap((k, v) => find(m.valueSchema, v, path :+ k)).nextOption()
      case _                                           => None
    inner.orElse(
      Option.when(JsonCodec.jsonDecoder(schema.asInstanceOf[Schema[Any]]).fromJsonAST(json).isLeft)(here(schema, json, path))
    )

  private def element(s: Schema[?], xs: Chunk[Json], path: List[String]): Option[Issue] =
    xs.iterator.zipWithIndex.flatMap((x, i) => find(s, x, path :+ s"[$i]")).nextOption()

  /** JSON Schema 写成一句「该是什么」。 */
  private def shape(j: Json): String =
    def field(k: String): Option[Json] = ToolArgs.field(j, k)
    (field("type"), field("enum"), field("oneOf")) match
      case (_, Some(Json.Arr(vs)), _) => s"取值之一：${vs.map(v => v.asString.getOrElse(v.toString)).mkString("、")}"
      case (_, _, Some(_))            => "对象（几种写法之一，见参数说明）"
      case (Some(Json.Str("array")), _, _) => s"数组（每项是${field("items").fold("任意值")(shape)}）"
      case (Some(Json.Str("object")), _, _) => if field("properties").isDefined then "对象（字段见参数说明）" else "对象"
      case (Some(Json.Str(t)), _, _)  => typeName.getOrElse(t, t)
      case _                          => "见参数说明"

  private val typeName = Map("string" -> "字符串", "integer" -> "整数", "number" -> "数字", "boolean" -> "布尔值（true / false）")

  /** 收到的是哪种 JSON 值（不写值本身）。 */
  private def kindOf(j: Json): String = j match
    case _: Json.Str  => "字符串"
    case _: Json.Num  => "数字"
    case _: Json.Bool => "布尔值"
    case _: Json.Arr  => "数组"
    case _: Json.Obj  => "对象"
    case Json.Null    => "null"

  private[toolkit] def describe(i: Issue): String =
    val problem = i.problem match
      case Problem.Missing             => "缺少这个必填参数"
      case Problem.Unknown             => "没有这个参数"
      case Problem.Duplicate           => "这个参数写了不止一次"
      case Problem.Mismatch(want, got) => s"类型不对，该是$want，收到的是$got"
      case Problem.Invalid(want)       => s"取值不合格，该是$want"
    val path  = i.path.foldLeft("")((acc, p) => if p.startsWith("[") || acc.isEmpty then acc + p else s"$acc.$p")
    val where = if path.isEmpty then "参数整体" else s"参数 `$path`"
    s"$where：$problem。请对照参数说明改了再调用。"

  /** 顶层带 [[sensitive]] 注解的字段名。 */
  def sensitiveFields(schema: Schema[?]): Set[String] = unwrap(schema) match
    case r: Schema.Record[?] => r.fields.filter(_.annotations.exists(_.isInstanceOf[sensitive])).map(_.name.toString).toSet
    case _                   => Set.empty

  /** 给模型看的 JSON Schema（draft 2020-12 子集）：对象、数组、基本类型、可选、默认值、只有名字的枚举、字段说明，
    * 以及带 `@discriminatorName` 的分支类型（`oneOf`，每支的对象多一个取固定值的分支名字段）。
    */
  def jsonSchema(schema: Schema[?]): Json = toJson(schema, None)

  private def unwrap(s: Schema[?]): Schema[?] = s match
    case l: Schema.Lazy[?]               => unwrap(l.schema)
    case t: Schema.Transform[?, ?, ?]    => unwrap(t.schema)
    case other                           => other

  /** 给模型看的说明只认显式 `@description`：zio-schema 的 `DeriveSchema` 还会把类型上的 scaladoc 原样（以 doc 注释开头记号起头）包成同一种注解，那是写给开发者的，不进 schema。 */
  private def descriptionOf(annotations: Chunk[Any]): Option[String] =
    annotations.collectFirst { case d: description if !d.text.startsWith("/**") => d.text }

  private def obj(fields: (String, Json)*): Json = Json.Obj(Chunk.fromIterable(fields))

  /** 给对象设一个键，已有的同名键被替换：JSON 对象里重复的键会被上游拒绝（#1645），外层（字段）的说明比类型自带的具体。 */
  private def put(j: Json, key: String, v: Option[Json]): Json = (j, v) match
    case (Json.Obj(fs), Some(value)) => Json.Obj(fs.filterNot(_._1 == key) :+ (key -> value))
    case _                           => j

  private def withDescription(j: Json, d: Option[String]): Json = put(j, "description", d.map(Json.Str(_)))

  private def toJson(schema: Schema[?], desc: Option[String]): Json =
    val body = unwrap(schema) match
      case r: Schema.Record[?] =>
        val props = r.fields.map { f =>
          val d       = descriptionOf(f.annotations)
          val default = f.annotations.collectFirst { case fieldDefaultValue(v) => v }
          val base    = toJson(f.schema, d)
          val withDefault = put(base, "default", default.flatMap(encodeDefault(f.schema, _)))
          f.name.toString -> withDefault
        }
        val required = r.fields.filterNot(f => f.optional || isOptional(f.schema)).map(f => Json.Str(f.name.toString))
        val parts = List(
          "type"                 -> Json.Str("object"),
          "properties"           -> Json.Obj(props),
          "additionalProperties" -> Json.Bool(false)
        ) ++ Option.when(required.nonEmpty)("required" -> Json.Arr(required))
        withDescription(obj(parts*), descriptionOf(r.annotations))
      case o: Schema.Optional[?]          => toJson(o.schema, None)
      case s: Schema.Sequence[?, ?, ?]    => obj("type" -> Json.Str("array"), "items" -> toJson(s.elementSchema, None))
      case s: Schema.Set[?]               => obj("type" -> Json.Str("array"), "items" -> toJson(s.elementSchema, None), "uniqueItems" -> Json.Bool(true))
      case m: Schema.Map[?, ?]            => obj("type" -> Json.Str("object"), "additionalProperties" -> toJson(m.valueSchema, None))
      case e: Schema.Enum[?] if e.cases.forall(c => isSingleton(c.schema)) =>
        withDescription(obj("type" -> Json.Str("string"), "enum" -> Json.Arr(e.cases.map(c => Json.Str(caseLabel(c))))), descriptionOf(e.annotations))
      case Tagged(e, tag) =>
        val branches = e.cases.map { c =>
          toJson(c.schema, descriptionOf(c.annotations)) match
            case Json.Obj(fs) =>
              val tagged = fs.map {
                case ("properties", Json.Obj(ps)) => "properties" -> Json.Obj((tag -> obj("const" -> Json.Str(caseLabel(c)))) +: ps)
                case ("required", Json.Arr(rs))   => "required"   -> Json.Arr(Json.Str(tag) +: rs)
                case other                         => other
              }
              Json.Obj(if tagged.exists(_._1 == "required") then tagged else tagged :+ ("required" -> Json.Arr(Json.Str(tag))))
            case other => other
        }
        withDescription(obj("oneOf" -> Json.Arr(branches)), descriptionOf(e.annotations))
      case Schema.Primitive(t, ann) =>
        ann.collectFirst { case choices(vs) => vs } match
          case Some(vs) => obj("type" -> Json.Str("string"), "enum" -> Json.Arr(Chunk.fromIterable(vs.map(Json.Str(_)))))
          case None     => primitive(t)
      case _                      => obj()
    withDescription(body, desc)

  /** 枚举值在 JSON 里的写法：有 `@caseName` 用它（解码也认它），否则用名字。 */
  private def caseLabel(c: Schema.Case[?, ?]): String =
    c.annotations.collectFirst { case caseName(n) => n }.getOrElse(c.id)

  /** 带 `@discriminatorName` 的分支类型与它的分支名字段。 */
  private object Tagged:
    def unapply(s: Schema[?]): Option[(Schema.Enum[?], String)] = s match
      case e: Schema.Enum[?] => e.annotations.collectFirst { case discriminatorName(t) => e -> t }
      case _                 => None

  private def isSingleton(s: Schema[?]): Boolean = unwrap(s) match
    case r: Schema.Record[?] => r.fields.isEmpty
    case _                   => false

  private def isOptional(s: Schema[?]): Boolean = unwrap(s) match
    case _: Schema.Optional[?] => true
    case _                     => false

  private def encodeDefault(s: Schema[?], v: Any): Option[Json] =
    // 可选参数缺省为 None 时不写 default
    JsonCodec.jsonEncoder(s.asInstanceOf[Schema[Any]]).toJsonAST(v).toOption.filter(_ != Json.Null)

  private def primitive(t: StandardType[?]): Json = t match
    case StandardType.StringType                                                   => obj("type" -> Json.Str("string"))
    case StandardType.BoolType                                                     => obj("type" -> Json.Str("boolean"))
    case StandardType.IntType | StandardType.LongType | StandardType.ShortType |
        StandardType.ByteType | StandardType.BigIntegerType                        => obj("type" -> Json.Str("integer"))
    case StandardType.DoubleType | StandardType.FloatType | StandardType.BigDecimalType => obj("type" -> Json.Str("number"))
    case _                                                                         => obj("type" -> Json.Str("string"))
