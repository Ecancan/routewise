import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { once } from 'node:events';
import { openEditor } from './free-files.mjs';
import { MODEL, SOCKET, TURNS, ERRORS, RECEIPT, Fault, need, reader, writer, shape, text } from './free-wire.mjs';

const loop = fileURLToPath(new URL('./free-loop.mjs', import.meta.url));
const wire = fileURLToPath(new URL('./free-wire.mjs', import.meta.url));

// Production entry pins both mounts. The arguments to this JS function are a fixture seam only.
export async function runEditor(cfg, root = '/work', socket = SOCKET) {
  need(shape(cfg,'v','model','prompt','paths','seconds') && cfg.v === 1 && cfg.model === MODEL &&
    text(cfg.prompt,64*1024) && cfg.prompt.trim() && Number.isInteger(cfg.seconds) && cfg.seconds >= 1 && cfg.seconds <= 900);
  const deadline = AbortSignal.timeout(cfg.seconds*1000);
  const edit = await openEditor(root,cfg.paths);
  need(!deadline.aborted,'budget');
  // Only the handler has workspace access. The immutable loop gets pipes and the broker socket;
  // Podman's network=none is required because Node's allow-net cannot restrict addresses.
  const child = spawn(process.execPath,['--permission',`--allow-fs-read=${loop}`,`--allow-fs-read=${wire}`,'--allow-net',loop],
    {env:{},stdio:['pipe','pipe','pipe']});
  const closed = once(child,'close'); closed.catch(()=>{});
  child.stdin.on('error',()=>{});
  child.stderr.resume();
  const stop = () => child.kill('SIGKILL');
  deadline.addEventListener('abort',stop,{once:true});
  const next = reader(child.stdout), send = writer(child.stdin);
  let changed = false, receipt;
  try {
    await send({prompt:cfg.prompt,socket});
    let id = 0;
    for (let frame; (frame = await next()) !== null;) {
      need(!receipt && frame.v === 1 && frame.id === ++id && id <= TURNS);
      if (shape(frame,'v','id','receipt')) {
        need(typeof frame.receipt === 'string' && RECEIPT.test(frame.receipt) && !frame.receipt.endsWith('\n'));
        receipt = frame.receipt;
        continue;
      }
      const {v,id:got,op,...args} = frame;
      need(id < TURNS);
      const out = await edit({op,...args});
      if (op === 'replace' && out.ok && args.expect_sha256 !== out.result.sha256) changed = true;
      await send({v:1,id,...out});
    }
    const [code] = await closed;
    need(!deadline.aborted,'budget');
    // The child never forwards raw provider output. Use a separate fixed status code table.
    if (code !== 0) throw new Fault([...ERRORS][code-10] ?? 'editor_loop_failed');
    need(changed,'no_edit');
    need(receipt,'invalid_completion');
    return receipt;
  } finally {
    deadline.removeEventListener('abort',stop);
    child.stdin.destroy(); child.stdout.destroy();
    if (child.exitCode === null && child.signalCode === null) stop();
    await closed.catch(()=>{});
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    need(process.platform === 'linux' && process.argv.length === 2);
    const next = reader(process.stdin,256*1024);
    const cfg = await next(); need(cfg && await next() === null);
    process.stdout.write(JSON.stringify({receipt:await runEditor(cfg)})+'\n');
  } catch (e) {
    process.stderr.write(`factory-free: ${e instanceof Fault ? e.message : 'editor_failed'}\n`);
    process.exitCode = 1;
  }
}
