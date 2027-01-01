import { ed25519 } from '@noble/curves/ed25519.js'
import { secp256k1 } from '@noble/curves/secp256k1.js'
import { keccak_256 } from '@noble/hashes/sha3.js'
import { base58, base64, hex } from '@scure/base'
import { Unable } from './api/client'
import type { Algorithm, Identity } from './api/types'

// 读私钥、签名，都在这个页面里做。认得的写法同服务端的 `signing::Key::read`。

/** 按 SSH 的格式一段段读。 */
function reader(bytes: Uint8Array) {
  let at = 0
  const take = (length: number) => {
    const part = bytes.slice(at, (at += length))
    if (part.length !== length) throw new Unable('OpenSSH 私钥不完整')
    return part
  }
  const number = () => take(4).reduce((n, byte) => n * 256 + byte, 0)
  const field = () => take(number())
  return { take, number, field, word: () => new TextDecoder().decode(field()) }
}

const MAGIC = 'openssh-key-v1\0'

/** 不带口令的 OpenSSH 私钥文件里的种子。换行被删掉了也认。 */
function openssh(text: string): Uint8Array {
  const file = reader(decoded(() => base64.decode(text.replace(/-----(BEGIN|END) OPENSSH PRIVATE KEY-----/g, '').replace(/\s/g, ''))))
  if (new TextDecoder().decode(file.take(MAGIC.length)) !== MAGIC) throw new Unable('不是认得的 OpenSSH 私钥')
  if (file.word() !== 'none') throw new Unable("私钥带了口令：要用不带口令的（ssh-keygen -N ''）")
  file.field() // kdf 名、参数：没有口令时都是空的
  file.field()
  if (file.number() !== 1) throw new Unable('文件里要正好一把私钥')
  file.field() // 公钥
  const key = reader(file.field())
  key.take(8) // 两个相同的校验数
  if (key.word() !== 'ssh-ed25519') throw new Unable('不是 ed25519 的私钥')
  key.field() // 公钥
  return key.field().slice(0, 32)
}

function decoded(decode: () => Uint8Array): Uint8Array {
  try {
    return decode()
  } catch {
    throw new Unable('私钥的写法不对')
  }
}

function solana(text: string): Uint8Array {
  const pair = decoded(() => (text.startsWith('[') ? Uint8Array.from(JSON.parse(text) as number[]) : base58.decode(text)))
  const seed = pair.slice(0, 32)
  if (pair.length !== 64 || base58.encode(ed25519.getPublicKey(seed)) !== base58.encode(pair.slice(32))) {
    throw new Unable('不是认得的 ed25519 私钥（OpenSSH 私钥文件，或 64 字节的 Solana 私钥）')
  }
  return seed
}

function read(algorithm: Algorithm, text: string): Uint8Array {
  const key = text.trim()
  if (algorithm === 'ed25519') return key.includes('OPENSSH PRIVATE KEY') ? openssh(key) : solana(key)
  const scalar = decoded(() => hex.decode(key.replace(/^0x/i, '').toLowerCase()))
  if (!secp256k1.utils.isValidSecretKey(scalar)) throw new Unable('不是认得的以太坊私钥（64 位十六进制，在有效范围内）')
  return scalar
}

/** 公开身份。以太坊地址的大小写由服务端规整。 */
export function identify(algorithm: Algorithm, text: string): Identity {
  const key = read(algorithm, text)
  if (algorithm === 'ed25519') return { algorithm, address: base58.encode(ed25519.getPublicKey(key)) }
  const point = secp256k1.getPublicKey(key, false)
  return { algorithm, address: `0x${hex.encode(keccak_256(point.slice(1)).slice(-20))}` }
}

/** 签服务端给的字节。secp256k1 的是 32 字节摘要，结果是 r、s、奇偶位。 */
export function sign(algorithm: Algorithm, text: string, bytes: Uint8Array): Uint8Array {
  const key = read(algorithm, text)
  if (algorithm === 'ed25519') return ed25519.sign(bytes, key)
  const [parity, ...rs] = secp256k1.sign(bytes, key, { prehash: false, format: 'recovered' })
  return Uint8Array.from([...rs, parity ?? 0])
}
