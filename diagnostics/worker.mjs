import page from './panel.html'
import {handle} from './api.mjs'
export default {
 fetch(request,env){return handle(request,env,page)},
 async scheduled(_,env){
  await env.DB.batch([
   env.DB.prepare("DELETE FROM events WHERE at <= unixepoch()-2592000"),
   env.DB.prepare("DELETE FROM issues WHERE changed <= unixepoch()-2592000")
  ])
 }
}
