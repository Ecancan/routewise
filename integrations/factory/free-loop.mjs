import { createConnection } from 'node:net';
import { ERRORS, RECEIPT, ROUTE, TURNS, Fault, need, reader, writer, shape, validArgs, validResult, text } from './free-wire.mjs';

async function loop() {
  const recv = reader(process.stdin), reply = writer(process.stdout);
  const start = await recv();
  need(shape(start,'prompt','socket') && text(start.prompt,64*1024) && text(start.socket,512));
  const sock = createConnection({path:start.socket});
  sock.on('error',()=>{});
  const next = reader(sock), send = writer(sock);
  let payload = {prompt:start.prompt};
  try {
    for (let id = 1; id <= TURNS; id++) {
      await send({v:1,route:ROUTE,id,...payload});
      const turn = await next();
      need(turn?.v === 1 && turn.id === id);
      if (shape(turn,'v','id','error') && ERRORS.has(turn.error)) throw new Fault(turn.error);
      if (shape(turn,'v','id','done','receipt') && turn.done === true) {
        need(typeof turn.receipt === 'string' && RECEIPT.test(turn.receipt) && !turn.receipt.endsWith('\n'));
        await reply({v:1,id,receipt:turn.receipt});
        return;
      }
      need(shape(turn,'v','id','op','args') && validArgs(turn.op,turn.args),'invalid_completion');
      need(id < TURNS,'budget');
      await reply({v:1,id,op:turn.op,...turn.args});
      const r = await recv();
      need(r?.v === 1 && r.id === id);
      const {v,id:got,...result} = r;
      need(validResult(turn.op,result));
      payload = {result};
    }
    throw new Fault('budget');
  } finally { sock.destroy(); }
}

try { await loop(); }
catch (e) {
  const i = e instanceof Fault ? [...ERRORS].indexOf(e.message) : -1;
  process.exitCode = i < 0 ? 1 : i+10;
} finally { process.stdin.destroy(); }
