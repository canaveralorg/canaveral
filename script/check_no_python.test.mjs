import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { scan, violations } from './check_no_python.mjs';

test('dependency scanner distinguishes Swift imports from embedded interpreter source',()=>{
 const nativeImport = ['im','port'].join('') + ' os';
 const interpreter = ['py','thon'].join('');
 assert.deepEqual(violations('Helper.swift', nativeImport + '\nimport struct OSLog.Logger'), []);
 assert.ok(violations('Helper.swift', ['im', 'port socket'].join('')).includes('embedded interpreter source'));
 assert.ok(violations('tool.' + ['p','y'].join(''), nativeImport).includes('embedded interpreter source'));
 const heredoc = [interpreter + " <<'SOURCE'", nativeImport, 'SOURCE'];
 assert.ok(violations('build.sh', heredoc.join('\n')).length);
 assert.ok(violations('Helper.swift', heredoc.join('\n')).length);
 assert.ok(violations('Helper.swift', ['let recipe = #"""', interpreter + " <<'SOURCE'", nativeImport, 'SOURCE', '"""#'].join('\n')).length);
});

test('scanner checks untracked files and forgets deleted ones',t=>{
 const root=mkdtempSync(join(tmpdir(),'canaveral-scan-')),source=join(root,['bad','py'].join('.'));
 t.after(()=>rmSync(root,{recursive:true,force:true}));
 assert.equal(spawnSync('git',['init','--quiet',root]).status,0);
 writeFileSync(source,'');assert.ok(scan(root).length);
 rmSync(source);assert.deepEqual(scan(root),[]);
});
