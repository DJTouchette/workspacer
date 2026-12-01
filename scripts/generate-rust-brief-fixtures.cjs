#!/usr/bin/env node
// Reference output from the shipping TypeScript brief check, never reimplemented here.
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const root=path.resolve(__dirname,'..');
const ts=require(require.resolve('typescript',{paths:[path.join(root,'apps/desktop')]}));
const shared=JSON.parse(fs.readFileSync(path.join(root,'contracts/brief-board-cases.json'),'utf8'));
const loaded=new Map();
function loadTs(filename){filename=path.resolve(filename);if(loaded.has(filename))return loaded.get(filename);const context={exports:{},require:(spec)=>{if(!spec.startsWith('.'))return require(spec);return loadTs(path.resolve(path.dirname(filename),spec+'.ts'));}};loaded.set(filename,context.exports);vm.runInNewContext(ts.transpileModule(fs.readFileSync(filename,'utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS,target:ts.ScriptTarget.ES2022}}).outputText,context);return context.exports;}
const checker=loadTs(path.join(root,'apps/desktop/src/main/services/briefCheck.ts'));
const reports=shared.check.map(row=>({...row,expected:checker.checkNowSection(row.brief,checker.liveSessionIds(row.sessions),'fixture')}));
const reportOutput=JSON.stringify(reports,null,2)+'\n';const reportPath=path.join(root,'services/hub-rs/tests/fixtures/brief-reports.json');
if(process.argv.includes('--check')){if(fs.readFileSync(reportPath,'utf8')!==reportOutput)throw Error('Rust brief report fixture is stale');}else fs.writeFileSync(reportPath,reportOutput);
