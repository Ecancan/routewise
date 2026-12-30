import { randomUUID } from 'node:crypto'
import { chmodSync, closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { basename, dirname, join } from 'node:path'

function stat(path) {
  try { return lstatSync(path) } catch (error) { if (error.code !== 'ENOENT') throw error }
}

function directory(path, create = false) {
  const parent = dirname(path)
  if (parent !== path) directory(parent, create)
  const info = stat(path)
  if (info && !info.isDirectory()) throw new Error('Refusing a symlink or non-directory in the client install path.')
  if (!info && create) mkdirSync(path, {mode: 0o700})
  return info
}

export function privateDirectory(path) {
  const info = directory(path)
  if (!info) directory(path, true)
  else if (info.uid !== process.getuid() || (info.mode & 0o777) !== 0o700) {
    throw new Error('The Routewise client storage directory must be owned by this user and have mode 0700.')
  }
}

export function localFile(path) {
  directory(dirname(path))
  let fd
  try { fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK) }
  catch (error) {
    if (error.code === 'ENOENT') return undefined
    throw error
  }
  try {
    const info = fstatSync(fd)
    if (!info.isFile() || info.uid !== process.getuid() || info.size > 4 * 1024 * 1024) {
      throw new Error('Refusing a non-regular, oversized or unowned client file.')
    }
    const bytes = readFileSync(fd)
    const text = bytes.toString('utf8')
    if (!bytes.equals(Buffer.from(text))) throw new Error('Existing client file is not UTF-8; no config was overwritten.')
    return {text, mode: info.mode & 0o777}
  } finally { closeSync(fd) }
}

export function saveFile(path, text, {backup = false, before = localFile(path), mode = before?.mode ?? 0o600} = {}) {
  if (before?.text === text && before?.mode === mode) return
  const dir = dirname(path)
  directory(dir, true)
  const current = localFile(path)
  if (current?.text !== before?.text || current?.mode !== before?.mode) {
    throw new Error('Client config changed during setup. Close the editor and rerun setup.')
  }
  const id = randomUUID()
  if (backup && before) writeFileSync(`${path}.routewise-${id}.bak`, before.text, {mode: 0o600, flag: 'wx'})
  const temp = join(dir, `.${basename(path)}.${id}.tmp`)
  writeFileSync(temp, text, {mode: 0o600, flag: 'wx'})
  try {
    chmodSync(temp, mode)
    renameSync(temp, path)
  } finally { rmSync(temp, {force: true}) }
}
