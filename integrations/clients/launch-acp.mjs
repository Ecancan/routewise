// The installer copies this entry point and the existing ACP bridge next to each other.
import { readFileSync } from 'node:fs'
import { readToken, safeOrigin } from './connection.mjs'

try {
  // Installed IDE registrations need no environment injection or shell. Generic
  // ACP hosts can also supply the URL and token file together explicitly.
  const {ROUTEWISE_URL: url, ROUTEWISE_TOKEN_FILE: tokenFile, ROUTEWISE_MODEL: model} = process.env
  const config = process.argv[2] === '--env'
    ? {origin: url, tokenFile, model}
    : JSON.parse(readFileSync(new URL('./connection.json', import.meta.url), 'utf8'))
  process.env.ROUTEWISE_URL = safeOrigin(config.origin)
  readToken(config.tokenFile)
  delete process.env.ROUTEWISE_TOKEN
  process.env.ROUTEWISE_TOKEN_FILE = config.tokenFile
  process.env.ROUTEWISE_MODEL = config.model ?? 'auto'
  await import('./routewise-acp.mjs')
  delete process.env.ROUTEWISE_TOKEN
} catch {
  console.error('Routewise ACP startup failed. Check the HTTPS/loopback origin, private token file and local adapter installation.')
  process.exitCode = 1
}
