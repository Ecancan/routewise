import { constants, openSync, closeSync, fstatSync, readFileSync } from 'node:fs'
import { isAbsolute } from 'node:path'

export function safeOrigin(raw) {
  const invalid = () => new Error('Use an HTTPS origin or http://127.0.0.1[:port], without credentials, paths, queries or fragments.')
  if (typeof raw !== 'string' || !/^https?:\/\/[^/?#@\\\s\p{Cc}]+\/?$/u.test(raw)) throw invalid()
  let url
  try { url = new URL(raw) } catch { throw invalid() }
  if (url.protocol === 'http:' && !/^http:\/\/127\.0\.0\.1(?::\d+)?\/?$/.test(raw)) throw invalid()
  if (url.protocol === 'https:' && process.env.NODE_TLS_REJECT_UNAUTHORIZED === '0') {
    throw new Error('Re-enable TLS certificate verification before using HTTPS.')
  }
  return url.origin
}

export function validateToken(token) {
  if (token.length > 4096 || !/^[A-Za-z0-9._~+/-]+=*$/.test(token)) {
    throw new Error('Expected one valid Routewise bearer token.')
  }
  return token
}

export function readToken(path) {
  if (!path || !isAbsolute(path)) throw new Error('Use an absolute path to a private token file.')
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  try {
    const info = fstatSync(fd)
    if (!info.isFile() || info.uid !== process.getuid() || (info.mode & 0o777) !== 0o600 || info.size > 4098) {
      throw new Error('Token file must be owned by this user and have mode 0600.')
    }
    return validateToken(readFileSync(fd, 'utf8').replace(/\r?\n$/, ''))
  } finally { closeSync(fd) }
}
