import { spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { createInterface } from 'node:readline'
import assert from 'node:assert/strict'
import { once } from 'node:events'
const server = createServer(async (req, res) => {
  assert.equal(req.headers['x-routewise-bridge'], 'acp')
  assert.equal(req.headers.authorization, 'Bearer test')
  let body = ''
  for await (const chunk of req) body += chunk
  const { messages } = JSON.parse(body)
  res.end(JSON.stringify({choices:[{message:{content:String(messages.length)}}]}))
})
server.listen(0,'127.0.0.1')
await once(server,'listening')
const child = spawn(process.execPath,['routewise-acp.mjs'], {cwd:new URL('.',import.meta.url),env:{ROUTEWISE_URL:`http://127.0.0.1:${server.address().port}`,ROUTEWISE_TOKEN:'test'}})
child.stderr.pipe(process.stderr)
const lines = createInterface({input:child.stdout})[Symbol.asyncIterator]()
const read = async () => JSON.parse((await lines.next()).value)
let id=0
function send(method, params) {child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:++id,method,params})+'\n')}
try {
  send('initialize',{protocolVersion:1,clientCapabilities:{}})
  assert.equal((await read()).result.protocolVersion,1)
  send('session/new',{cwd:process.cwd(),mcpServers:[]})
  const {sessionId} = (await read()).result
  for (const expected of ['1','3']) {
    send('session/prompt',{sessionId,prompt:[{type:'text',text:'test'}]})
    assert.equal((await read()).params.update.content.text,expected)
    assert.equal((await read()).result.stopReason,'end_turn')
  }
  send('session/prompt',{sessionId,prompt:[{type:'image'}]})
  assert.equal((await read()).error.code,-32602)
  console.log('ACP stdio: handshake, session, two turns, unsupported input passed')
} finally {child.kill();server.close()}
