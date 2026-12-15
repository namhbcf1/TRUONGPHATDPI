// node --test test.mjs (Node 24+). No network or production credentials.
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {DatabaseSync} from 'node:sqlite'
import {handle} from './api.mjs'

test('authenticated triage, privacy, idempotency and regressions',async()=>{
 const db=new DatabaseSync(':memory:')
 db.exec(readFileSync(new URL('schema.sql',import.meta.url),'utf8'))
 let forwarded=null
 const env={ADMIN_KEY:'x'.repeat(40),LIMIT:{limit:async()=>({success:true})},
 TPCOM:{async fetch(r){forwarded=await r.json();return new Response(null,{status:204})}},
 DB:{prepare(sql){return {bind(...args){
 const stmt=db.prepare(sql)
 return {run:()=>stmt.run(...args),all:()=>({results:stmt.all(...args)})}
 }}}}}
 const call=(path,body,admin=false)=>handle(new Request('https://test.invalid'+path,{
 method:body?'POST':'GET',headers:{'Content-Type':'application/json',Authorization:admin?'Bearer '+env.ADMIN_KEY:''},
 body:body?JSON.stringify(body):undefined}),env,'')
 const event={id:'a'.repeat(32),code:'mic',version:'1.1.5',build:26100,model:'Example 15',line:0,at:Math.floor(Date.now()/1000)}
 const fullEvent={id:'c'.repeat(32),code:'fan',version:'1.1.6',build:26100,model:'MSI Prestige 13 Evo A13M',cpu:'Intel Core i7-1360P',gpu:'Intel Iris Xe Graphics',ram:'16 GB',board:'MSI MS-13Q1',line:0,at:Math.floor(Date.now()/1000)}
 const send=e=>call('/v1/events',e)
 const summary=async()=> (await (await call('/api/summary',null,true)).json()).rows
 assert.equal((await call('/api/summary')).status,401)
 assert.equal((await call('/api/state',event)).status,401)
 for(const patch of [{code:'other'},{model:'<html>'},{model:'SN123456789'},{user:'name'},{at:0},{build:-1},{model:'m'.repeat(2000)}]){
 assert.equal((await send({...event,...patch})).status,400)
 }
 for(const patch of [{cpu:'<script>'},{gpu:'SN123456789'},{ram:''},{board:'b'.repeat(100)}]){
 assert.equal((await send({...fullEvent,...patch})).status,400)
 }
 assert.equal((await send(event)).status,204)
 await send(event)
 assert.equal((await send(fullEvent)).status,204)
 const rows=await summary()
 assert.equal(rows.find(r=>r.code==='mic').n,1)
 const fanRow=rows.find(r=>r.code==='fan')
 assert.equal(fanRow.cpu,'Intel Core i7-1360P')
 assert.equal(fanRow.gpu,'Intel Iris Xe Graphics')
 assert.equal(fanRow.ram,'16 GB')
 assert.equal(fanRow.board,'MSI MS-13Q1')
 const overview=await (await call('/api/overview')).json()
 const micOv=overview.rows.find(r=>r.code==='mic')
 assert.equal(micOv.n,1)
 assert.equal(micOv.build,26100)
 assert.equal(micOv.model,'Example 15')
 assert.equal(micOv.cpu,'')
 assert.equal(micOv.line,0)
 assert.equal((await send({...fullEvent,id:'f'.repeat(32),model:'truongphatcom Laptop',version:'3.4.2'})).status,204)
 assert.equal(forwarded?.model,'truongphatcom Laptop')
 assert.equal((await summary()).some(r=>r.model==='truongphatcom Laptop'),false)
 assert.equal((await call('/api/state',{...event,state:'fixed'},true)).status,204)
 const stateOf=async e=>(await summary()).find(r=>r.code===e.code&&r.line===e.line&&r.version===e.version).state
 assert.equal(await stateOf(event),'fixed')
 assert.equal(await stateOf(fullEvent),'open')
 const launch={...fullEvent,id:'d'.repeat(32),code:'heartbeat',version:'3.4.0'}
 assert.equal((await send(launch)).status,204)
 assert.equal((await summary()).find(r=>r.code==='heartbeat').n,1)
 const publicRows=async()=> (await (await call('/api/overview?days=30')).json()).rows
 assert.equal((await publicRows()).some(r=>r.code==='heartbeat'),false)
 assert.equal((await send({...launch,id:'e'.repeat(32),code:'startup'})).status,204)
 assert.equal((await publicRows()).find(r=>r.code==='startup').state,'open')
 db.exec('UPDATE issues SET changed=changed-2; UPDATE events SET received=received-3')
 await send({...event,id:'b'.repeat(32)})
 assert.equal(await stateOf(event),'again')
 assert.equal(await stateOf(fullEvent),'open')
 env.LIMIT.limit=async()=>({success:false})
 assert.equal((await send(event)).status,429)
 db.close()
})
