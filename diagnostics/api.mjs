const codes = new Set("panic startup admin driver dns engine_start engine_exit engine_recovery mic mic_stream output_stream denoise speaker cable fan update_check update_download update_apply test".split(" "))
const states = new Set(["open","working","fixed"])
const headers={"Cache-Control":"no-store","X-Content-Type-Options":"nosniff","Referrer-Policy":"no-referrer","Content-Security-Policy":"default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"}
function reply(status,data=null){return new Response(data,{status,headers})}
function group(e){
 return e && codes.has(e.code) && Number.isInteger(e.line) && e.line>=0 && e.line<=10000000 && (e.code==="panic"||e.line===0)
 && typeof e.version==='string' && /^\d{1,4}\.\d{1,4}\.\d{1,4}$/.test(e.version)
}
export function valid(e,now){
 return group(e) && Object.keys(e).sort().join()==="at,build,code,id,line,model,version"
 && typeof e.id==="string" && /^[a-f0-9]{32}$/.test(e.id)
 && Number.isInteger(e.at) && e.at>=now-604860 && e.at<=now+300
 && Number.isInteger(e.build) && e.build>=0 && e.build<1000000
 && typeof e.model==="string" && /^[a-zA-Z0-9 ._()-]{1,48}$/.test(e.model) && !/\d{8}/.test(e.model)
}
async function read(req){
 if(!req.headers.get('content-type')?.startsWith('application/json')||!req.body)return null
 const reader=req.body.getReader(),decoder=new TextDecoder()
 let n=0,s=''
 while(true){
  const {done,value}=await reader.read()
  if(done)break
  if((n+=value.length)>1024){await reader.cancel();return null}
  s+=decoder.decode(value,{stream:true})
 }
 try{return JSON.parse(s+decoder.decode())}catch{return null}
}
async function authorized(req,key){
 if(!key||key.length<32)return false
 const hash=async s=>new Uint8Array(await crypto.subtle.digest("SHA-256",new TextEncoder().encode(s)))
 const a=await hash(req.headers.get("Authorization")||""), b=await hash("Bearer "+key)
 let diff=0
 for(let i=0;i<a.length;i++)diff|=a[i]^b[i]
 return diff===0
}
export async function handle(req,env,page){
 const url=new URL(req.url),path=url.pathname
 if(req.method==="GET"&&path==="/")return new Response(page,{headers:{...headers,"Content-Type":"text/html; charset=utf-8"}})
 const ingest=path==="/v1/events"&&req.method==="POST"
 const overview=path==="/api/overview"&&req.method==="GET"
 if(!overview&&!ingest&&!["/api/summary","/api/state"].includes(path))return reply(404)
 if(!(await env.LIMIT.limit({key:(ingest?"report":"admin")+(req.headers.get("CF-Connecting-IP")||"local")})).success)return reply(429)
 if(!overview&&!ingest&&!await authorized(req,env.ADMIN_KEY))return reply(401)
 const db=env.DB
 if(ingest){
  const e=await read(req)
  if(!valid(e,Math.floor(Date.now()/1000)))return reply(400)
  await db.prepare("INSERT OR IGNORE INTO events(id,code,version,build,model,at,line) VALUES(?,?,?,?,?,?,?)").bind(e.id,e.code,e.version,e.build,e.model,e.at,e.line).run()
  return reply(204)
 }
 if(path==="/api/state"&&req.method==="POST"){
  const e=await read(req)
  if(!group(e)||!states.has(e.state))return reply(400)
  await db.prepare("INSERT OR REPLACE INTO issues(code,line,version,state) VALUES(?,?,?,?)").bind(e.code,e.line,e.version,e.state).run()
  return reply(204)
 }
 if(!overview&&(path!=="/api/summary"||req.method!=="GET"))return reply(405)
 const days=Number(url.searchParams.get("days")||7)
 if(![1,7,30].includes(days))return reply(400)
 if(overview){
  const {results}=await db.prepare(`SELECT e.code,0 AS line,e.version,
    CASE WHEN e.build>=22000 THEN '11' WHEN e.build>=10240 THEN '10' ELSE '—' END AS build,
    'Tổng hợp' AS model,date(e.at,'unixepoch','+7 hours') day,count(*) n,
    min((e.at+25200)/86400)*86400-25200 AS first,max((e.at+25200)/86400)*86400-25200 AS last,
    CASE WHEN i.state='fixed' AND max(e.received)>i.changed THEN 'again' ELSE coalesce(i.state,'open') END state
    FROM events e LEFT JOIN issues i USING(code,line,version)
    WHERE e.at>=unixepoch()-?
    GROUP BY e.code,e.version,4,day,coalesce(i.state,'open'),i.changed
    ORDER BY day DESC LIMIT 5001`).bind(days*86400).all()
  return Response.json({rows:results.slice(0,5000),truncated:results.length>5000},{headers})
 }
 const {results}=await db.prepare("SELECT e.code,e.line,e.version,e.build,e.model,date(e.at,'unixepoch','+7 hours') day,count(*) n,min(e.at) first,max(e.at) last,CASE WHEN i.state='fixed' AND max(e.received)>i.changed THEN 'again' ELSE coalesce(i.state,'open') END state FROM events e LEFT JOIN issues i USING(code,line,version) WHERE e.at>=unixepoch()-? GROUP BY e.code,e.line,e.version,e.build,e.model,day ORDER BY last DESC LIMIT 5001").bind(days*86400).all()
 return Response.json({rows:results.slice(0,5000),truncated:results.length>5000},{headers})
}
