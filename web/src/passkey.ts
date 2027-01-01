import { base64, base64urlnopad } from '@scure/base'
import { Unable } from './api/client'
import type { Algorithm, Passkey, PasskeyBox, SecretUsage } from './api/types'

// 用 passkey 给 secret 加密解密，都在浏览器里：WebAuthn 的 PRF 扩展给出一段固定的字节，派生出 AES 密钥。服务端只存密文。
// 每个要用户确认的函数都得在点击里直接调，之前不能等网络：Safari 只认点击里的。

/** 改了就解不开已有的。 */
const PRF_INPUT = 'muliao vault prf v1'
const KEY_INFO = 'muliao vault aes-gcm v1'

type Bytes = Uint8Array<ArrayBuffer>
const utf8 = (text: string) => new TextEncoder().encode(text) as Bytes
const random = (length: number) => crypto.getRandomValues(new Uint8Array(length))
const here = () => location.hostname
const prf = { prf: { eval: { first: utf8(PRF_INPUT) } } }

/** 这个地址上能不能用 passkey：不能绑 IP；绑了 localhost 以后只有本机解得开。 */
export const available = () => window.isSecureContext && 'PublicKeyCredential' in window && here().includes('.') && !/^[\d.]+$/.test(here())

/** 加密时的附加数据。只能签名的不一样，所以按取值的办法解不开。 */
export const purpose = (name: string, usage: SecretUsage, algorithm: Algorithm | null) =>
  usage === 'sign' && algorithm !== null ? `signing:${algorithm}:${name}` : name

export async function keyOf(secret: BufferSource): Promise<CryptoKey> {
  const base = await crypto.subtle.importKey('raw', secret, 'HKDF', false, ['deriveKey'])
  const how = { name: 'HKDF', hash: 'SHA-256', salt: new Uint8Array(0), info: utf8(KEY_INFO) }
  return crypto.subtle.deriveKey(how, base, { name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt'])
}

export async function encrypt(key: CryptoKey, about: string, text: string): Promise<Pick<PasskeyBox, 'iv' | 'ciphertext'>> {
  const iv = random(12)
  const sealed = await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData: utf8(about) }, key, utf8(text))
  return { iv: base64.encode(iv), ciphertext: base64.encode(new Uint8Array(sealed)) }
}

/** `abouts`：依次试。 */
export async function decrypt(key: CryptoKey, abouts: string[], { iv, ciphertext }: Pick<PasskeyBox, 'iv' | 'ciphertext'>): Promise<string> {
  for (const about of abouts) {
    const how = { name: 'AES-GCM', iv: base64.decode(iv) as Bytes, additionalData: utf8(about) }
    const plain = await crypto.subtle.decrypt(how, key, base64.decode(ciphertext) as Bytes).catch(() => null)
    if (plain !== null) return new TextDecoder().decode(plain)
  }
  throw new Unable('解不开：选的不是加密时那把 passkey，或者密文被改过')
}

const elsewhere = (rp: string) => new Unable(`passkey 绑在 ${rp}，请在 https://${rp} 打开这一页`)

/** 请用户确认；取消、不支持都说成人话。 */
async function confirmed(ask: Promise<Credential | null>): Promise<PublicKeyCredential> {
  const given = await ask.catch((e: unknown) => {
    const cancelled = e instanceof DOMException && e.name === 'NotAllowedError'
    throw new Unable(cancelled ? '没有用 passkey 确认（取消了、超时了，或者这台设备上没有那把 passkey）' : `passkey 出错：${String(e)}`)
  })
  if (given === null) throw new Unable('没有用 passkey 确认')
  return given as PublicKeyCredential
}

/** 用一把已有的 passkey 得到密钥，用户确认一次。 */
async function derive({ rp, credential }: Passkey): Promise<CryptoKey> {
  if (rp !== here()) throw elsewhere(rp)
  const given = await confirmed(
    navigator.credentials.get({
      publicKey: {
        challenge: random(32),
        rpId: rp,
        allowCredentials: [{ type: 'public-key', id: base64urlnopad.decode(credential.replace(/=+$/, '')) as Bytes }],
        userVerification: 'required',
        extensions: prf,
      },
    }),
  )
  const secret = given.getClientExtensionResults().prf?.results?.first
  if (secret === undefined) throw new Unable('浏览器没有给出密钥：要 Safari 18、iOS 18 或 Chrome 116 以上，并用支持 PRF 的 passkey')
  return keyOf(secret)
}

/** 新建了、但浏览器要再确认一次才给密钥的那把。 */
let pending: string | null = null

async function create(): Promise<[Passkey, CryptoKey]> {
  const given = await confirmed(
    navigator.credentials.create({
      publicKey: {
        rp: { id: here(), name: 'muliao' },
        user: { id: random(16), name: 'muliao vault', displayName: 'muliao vault' },
        challenge: random(32),
        pubKeyCredParams: [
          { type: 'public-key', alg: -7 },
          { type: 'public-key', alg: -257 },
        ],
        authenticatorSelection: { residentKey: 'required', userVerification: 'required' },
        extensions: prf,
      },
    }),
  )
  const credential = base64urlnopad.encode(new Uint8Array(given.rawId))
  const made = given.getClientExtensionResults().prf
  if (made?.results?.first !== undefined) return [{ rp: here(), credential }, await keyOf(made.results.first)]
  if (made?.enabled !== true) throw new Unable('这把 passkey 不支持 PRF，不能用来加密：换用系统钥匙串（iCloud 钥匙串、Google 密码管理器）的')
  pending = credential
  throw new Unable('passkey 建好了，浏览器还要再确认一次才能加密：请再点一次保存')
}

/** 加密一个新的值。`known`：用过的 passkey，有这个域名的就接着用，一把都没有才新建。 */
export async function seal(known: Passkey[], about: string, text: string): Promise<PasskeyBox> {
  const mine = known.find((p) => p.rp === here()) ?? (pending === null ? undefined : { rp: here(), credential: pending })
  if (mine === undefined && known[0] !== undefined) throw elsewhere(known[0].rp)
  const [passkey, key] = mine === undefined ? await create() : [mine, await derive(mine)]
  return { ...passkey, ...(await encrypt(key, about, text)) }
}

/** 解开几个：同一把 passkey 的只用确认一次。 */
export async function unseal(boxes: { sealed: PasskeyBox; abouts: string[] }[]): Promise<string[]> {
  const keys = new Map<string, CryptoKey>()
  const texts: string[] = []
  for (const { sealed, abouts } of boxes) {
    const key = keys.get(sealed.credential) ?? (await derive(sealed))
    keys.set(sealed.credential, key)
    texts.push(await decrypt(key, abouts, sealed))
  }
  return texts
}
