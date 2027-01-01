import { base64, hex } from '@scure/base'
import { readFileSync } from 'node:fs'
import { expect, test } from 'vitest'
import { identify, sign } from './keypair'
import { decrypt, encrypt, keyOf, purpose } from './passkey'

// 服务端用的同一份：ethers、@solana/web3.js 生成的
const vectors = JSON.parse(readFileSync(new URL('../../crates/server/src/signing/vectors.json', import.meta.url), 'utf8'))

test('和服务端认出同一个身份、签出同样的签名', () => {
  expect(identify('secp256k1', vectors.ethKey).address).toBe(vectors.ethAddress.toLowerCase())
  const { digest, sig } = vectors.mail
  const signature = sign('secp256k1', vectors.ethKey, hex.decode(digest.slice(2)))
  const last = signature[64] ?? 0
  expect(`0x${hex.encode(signature.slice(0, 64))}${(last + 27).toString(16)}`).toBe(sig)
  const { secretKeyB58, secretKeyJson, publicKey } = vectors.solana
  const array = typeof secretKeyJson === 'string' ? secretKeyJson : JSON.stringify(secretKeyJson)
  for (const text of [secretKeyB58, array]) expect(identify('ed25519', text)).toEqual({ algorithm: 'ed25519', address: publicKey })
})

test('读 OpenSSH 私钥，换行没了也行', () => {
  // ssh-keygen -t ed25519 -N '' 现生成的，没有用在任何地方
  const file = vectors.openssh.private as string
  for (const text of [file, file.replaceAll('\n', '')]) expect(identify('ed25519', text).address).toBe(vectors.openssh.address)
  expect(() => identify('ed25519', 'nonsense!')).toThrow('私钥')
  expect(() => identify('secp256k1', '00'.repeat(32))).toThrow('以太坊')
})

test('和旧版加密的一样，附加数据不对就解不开', async () => {
  const key = await keyOf(new Uint8Array(32).fill(7))
  const box = await encrypt(key, 'NAME', '值\n两行')
  expect(await decrypt(key, ['other', 'NAME'], box)).toBe('值\n两行')
  await expect(decrypt(key, ['NAME2'], box)).rejects.toThrow('解不开')
  expect(purpose('A', 'sign', 'ed25519')).toBe('signing:ed25519:A')
  expect(purpose('A', 'shell', 'ed25519')).toBe('A')
  // node 的 crypto 按旧版的写法（HKDF-SHA256、空盐、"muliao vault aes-gcm v1"）算出来的
  const { iv, ciphertext } = vectors.passkey
  expect(await decrypt(key, ['signing:ed25519:CA'], { iv, ciphertext })).toBe('hello')
  expect(base64.decode(iv)).toHaveLength(12)
})
