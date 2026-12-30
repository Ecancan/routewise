// Build a position-preserving JSON view to edit just the Routewise entry.
// Tokenize strings first so URLs and comment-like text in strings stay intact.
function mask(text) {
  return text.replace(/"(?:[^"\\]|\\[\s\S])*"|\/\/[^\r\n]*|\/\*[\s\S]*?\*\//g,
    token => token.startsWith('/') ? token.replace(/[^\r\n]/g, ' ') : token)
}

export function readObject(text, jsonc = true) {
  try {
    const source = jsonc ? mask(text).replace(/"(?:[^"\\]|\\[\s\S])*"|,(?=\s*[}\]])/g,
      token => token === ',' ? ' ' : token) : text
    const value = JSON.parse(source)
    if (!isObject(value)) throw new Error()
    return value
  } catch { throw new Error('Existing client config is invalid; no config was overwritten.') }
}

export const isObject = value => !!value && typeof value === 'object' && !Array.isArray(value)

// Called only after validating the document with JSON.parse. Iterate each
// property span, skipping balanced nested values, and leave siblings untouched.
function entry(source, start, name) {
  const tokens = /"(?:[^"\\]|\\[\s\S])*"|[{}\[\]:,]|[^\s{}\[\]:,"]+/gy
  const token = () => {
    while (/\s/.test(source[tokens.lastIndex] ?? '')) tokens.lastIndex++
    return tokens.exec(source)
  }
  tokens.lastIndex = start + 1
  let item = token()
  let member, count = 0
  while (item[0] !== '}') {
    const key = JSON.parse(item[0])
    token() // colon
    const first = token()
    if (first[0] === '{' || first[0] === '[') {
      for (let depth = 1; depth;) {
        const ch = token()[0]
        if (ch === '{' || ch === '[') depth++
        if (ch === '}' || ch === ']') depth--
      }
    }
    count++
    if (key === name) {
      if (member) throw new Error('Duplicate client config key; resolve it before applying.')
      member = {start: first.index, end: tokens.lastIndex}
    }
    item = token()
    if (item[0] === ',') item = token()
  }
  return {member, count}
}

export function mergeEntry(text, mapKey, id, value) {
  const source = mask(text)
  const root = source.indexOf('{')
  const parent = entry(source, root, mapKey)
  const printed = (v, indent) => JSON.stringify(v, null, 2).replaceAll('\n', '\n' + indent)
  const insert = (at, content) => text.slice(0, at) + content + text.slice(at)
  if (!parent.member) {
    return insert(root + 1, `\n  ${JSON.stringify(mapKey)}: ${printed({[id]: value}, '  ')}${parent.count ? ',' : ''}\n`)
  }
  const map = parent.member.start
  const child = entry(source, map, id)
  if (!child.member) {
    return insert(map + 1, `\n    ${JSON.stringify(id)}: ${printed(value, '    ')}${child.count ? ',' : ''}\n`)
  }
  const {start, end} = child.member
  return text.slice(0, start) + printed(value, '    ') + text.slice(end)
}
