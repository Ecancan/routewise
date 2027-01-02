import * as fs from 'node:fs/promises';
import { constants as C } from 'node:fs';
import { join, dirname } from 'node:path';
import { createHash, randomUUID } from 'node:crypto';
import { FILE, need, pathName, utf8, text, validArgs } from './free-wire.mjs';

const hash = b => createHash('sha256').update(b).digest('hex');
const deny = {ok:false,error:'denied'};
const good = result => ({ok:true,result});
const plain = st => st.isFile() && st.nlink === 1 && !(st.mode & 0o7111) && st.size <= FILE;
const inode = (a,b) => a.ino === b.ino && a.dev === b.dev;

// Worker owns the disposable tree; nobody else writes until this handler exits.
export async function openEditor(root, paths) {
  need(Array.isArray(paths) && paths.length > 0 && paths.length <= 128 && paths.every(pathName));
  const allowed = new Set(paths);
  need(allowed.size === paths.length && new Set(paths.map(p=>p.toLowerCase())).size === paths.length);
  need((await fs.lstat(root)).isDirectory() && await fs.realpath(root) === root);
  async function read(rel) {
    if (!allowed.has(rel)) return null;
    let path = root;
    try {
      const parts = rel.split('/');
      for (const [i,part] of parts.entries()) {
        if (!(await fs.readdir(path)).includes(part)) return null; // exact case/spelling
        path = join(path,part);
        const st = await fs.lstat(path);
        if (i === parts.length-1 ? !plain(st) : !st.isDirectory()) return null;
      }
      const handle = await fs.open(path,C.O_RDONLY | C.O_NOFOLLOW | C.O_NONBLOCK);
      try {
        const stat = await handle.stat(); if (!plain(stat)) return null;
        const buf = Buffer.alloc(stat.size+1);
        let size = 0;
        while (size < buf.length) {
          const {bytesRead} = await handle.read(buf,size,buf.length-size,size);
          if (!bytesRead) break;
          size += bytesRead;
        }
        if (size !== stat.size) return null;
        const body = utf8(buf.subarray(0,size)); if (!text(body)) return null;
        return {path,stat,body,sha256:hash(buf.subarray(0,size))};
      } finally { await handle.close(); }
    } catch (e) {
      if (['ENOENT','ENOTDIR','ELOOP','ERR_ENCODING_INVALID_ENCODED_DATA'].includes(e.code)) return null;
      throw e;
    }
  }
  return async ({op,...args}) => {
    need(validArgs(op,args));
    if (op === 'preflight') return {ok:false,error:'disabled'};
    if (op === 'list') {
      const supported = [];
      for (const rel of [...allowed].sort()) if (await read(rel)) supported.push(rel);
      return good({paths:supported});
    }
    const prev = await read(args.path);
    if (!prev) return deny;
    if (op === 'read') return good({text:prev.body,sha256:prev.sha256});
    if (prev.sha256 !== args.expect_sha256) return {ok:false,error:'stale'};
    const temp = join(dirname(prev.path),'.factory-'+randomUUID());
    const tmp = await fs.open(temp,'wx',0o600);
    try {
      try { await tmp.writeFile(args.text); await tmp.chmod(prev.stat.mode & 0o777); }
      finally { await tmp.close(); }
      const now = await read(args.path);
      if (!now || !inode(prev.stat,now.stat) || prev.stat.mode !== now.stat.mode) return deny;
      if (now.sha256 !== prev.sha256) return {ok:false,error:'stale'};
      await fs.rename(temp,prev.path);
      return good({sha256:hash(args.text)});
    } finally { await fs.rm(temp,{force:true}); }
  };
}
