import { request } from 'node:http';
import { isAbsolute } from 'node:path';

const routes = Object.freeze({ claude: ['/v1/messages', 'application/json'], codex: ['/v1/responses', 'text/event-stream'] });
const inputLimit = 256 * 1024;
const outputLimit = 2 * 1024 * 1024;
const bad = () => new Error('editor broker rejected');

// Created by trusted bootstrap with the image's exact broker mount; never from task/model data.
export function unixTransport(provider, socketPath) {
  if (!Object.hasOwn(routes, provider) || !isAbsolute(socketPath)) throw bad();
  const [route, mime] = routes[provider];
  return async (requested, payload, signal) => {
    if (requested !== route || !signal) throw bad();
    signal.throwIfAborted();
    const body = Buffer.from(JSON.stringify(payload));
    if (body.length > inputLimit) throw bad();
    return new Promise((resolve, reject) => {
      const req = request({ socketPath, path: route, method: 'POST', agent: false, signal, maxHeaderSize: 8192,
        headers: { 'Content-Type': 'application/json', 'Content-Length': body.length, Accept: mime } }, async res => {
        try {
          if (res.statusCode !== 200 || res.headers['content-type']?.split(';')[0].trim().toLowerCase() !== mime ||
              res.headers['content-encoding']) throw bad();
          const chunks = [];
          let bytes = 0;
          for await (const chunk of res) {
            bytes += chunk.length;
            if (bytes > outputLimit) throw bad();
            chunks.push(chunk);
          }
          if (!res.complete) throw bad();
          signal.throwIfAborted();
          const raw = new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(chunks));
          resolve(provider === 'claude' ? JSON.parse(raw) : raw);
        } catch { res.destroy(); reject(bad()); }
      });
      req.on('error', () => reject(bad()));
      req.end(body);
    });
  };
}
