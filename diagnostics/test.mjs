// node --test test.mjs (Node 24+). No network or production credentials.
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {DatabaseSync} from 'node:sqlite'
import {handle} from './api.mjs'

test('authenticated triage, privacy, idempotency and regressions',async()=>{
 const db=new DatabaseSync(':memory:')
 db.exec(readFileSync(new URL('schema.sql',import.meta.url),'utf8'))
 const env={ADMIN_KEY:'x'.repeat(40),LIMIT:{limit:async()=>({success:true})},
 DB:{prepare(sql){return {bind(...args){
 const stmt=db.prepare(sql)
 return {run:()=>stmt.run(...args),all:()=>({results:stmt.all(...args)})}
 }}}}}
 const call=(path,body,admin=false)=>handle(new Request('https://test.invalid'+path,{
 method:body?'POST':'GET',headers:{'Content-Type':'application/json',Authorization:admin?'Bearer '+env.ADMIN_KEY:''},
 body:body?JSON.stringify(body):undefined}),env,'')
 const event={id:'a'.repeat(32),code:'mic',version:'1.1.5',build:26100,model:'Example 15',line:0,at:Math.floor(Date.now()/1000)}
 const send=e=>call('/v1/events',e)
 const summary=async()=> (await (await call('/api/summary',null,true)).json()).rows
 assert.equal((await call('/api/summary')).status,401)
 assert.equal((await call('/api/state',event)).status,401)
 for(const patch of [{code:'other'},{model:'<html>'},{model:'SN123456789'},{user:'name'},{at:0},{build:-1},{model:'m'.repeat(2000)}]){
 assert.equal((await send({...event,...patch})).status,400)
 }
 assert.equal((await send(event)).status,204)
 await send(event)
 assert.equal((await summary())[0].n,1)
 const overview=await (await call('/api/overview')).json()
 assert.equal(overview.rows[0].n,1)
 assert.equal(overview.rows[0].build,'11')
 assert.equal(overview.rows[0].model,'Tổng hợp')
 assert.equal(overview.rows[0].line,0)
 assert.equal((await call('/api/state',{...event,state:'fixed'},true)).status,204)
 assert.equal((await summary())[0].state,'fixed')
 db.exec('UPDATE issues SET changed=changed-2; UPDATE events SET received=received-3')
 await send({...event,id:'b'.repeat(32)})
 assert.equal((await summary())[0].state,'again')
 env.LIMIT.limit=async()=>({success:false})
 assert.equal((await send(event)).status,429)
 db.close()
})
