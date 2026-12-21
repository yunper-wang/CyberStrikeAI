import { test, expect, visit, UI_PERMISSIONS } from './fixtures.mjs';
const config={fetch_enabled:false,http_enabled:false,record_http:false,record_llm:false,script_review:false,allow_private_http:false,retention_days:7,max_body_bytes:262144,sandbox:{enabled:false,image:'ghcr.io/sycun/cyberstrikeai:kali',network:'none',memory_mib:1024,cpus:1,pids:128}};
test.describe('global operations',()=>{
 test.use({appPermissions:[...UI_PERMISSIONS,'config:write']});
 test('configures shared services and checks sandbox availability',async({page,mockApi})=>{
  mockApi.respond('GET','/api/config/operations',{json:config});mockApi.respond('PUT','/api/config/operations',({body})=>({json:body}));mockApi.respond('GET','/api/config/operations/sandbox',{json:{available:false,instances:[]}});
  const main=await visit(page,'settings?section=operations');await main.getByRole('switch',{name:'启用网页正文读取 web_fetch'}).click();await main.getByRole('switch',{name:'审批时审查脚本快照'}).click();await main.getByRole('button',{name:'保存全局能力配置'}).click();
  await expect.poll(()=>mockApi.calls('PUT','/api/config/operations').length).toBe(1);expect(mockApi.calls('PUT','/api/config/operations')[0].body).toMatchObject({fetch_enabled:true,script_review:true,sandbox:{network:'none',enabled:false}});
  await main.getByRole('button',{name:'检查 Docker 与运行容器'}).click();await expect(main.getByText(/Docker 不可用.*0/)).toBeVisible();
 });
 test('opens scoped evidence and sends an edited replay only on explicit submit',async({page,mockApi})=>{
  const record={id:'fixture-evidence',kind:'http',source:'http_request',method:'GET',url:'https://example.com/a?b=%2f',status:200,duration_ms:20,sha256:'fixturehash',created_at:'2026-12-09T00:00:00Z',conversation_id:'fixture-conversation',payload:{request_headers:{Authorization:['[REDACTED]']},response_headers:{'Content-Type':['text/plain']}}};
  mockApi.respond('GET','/api/evidence',{json:{items:[record],next_offset:1,has_more:false}});mockApi.respond('GET','/api/evidence/fixture-evidence',{json:{record,request_text:'',response_text:'original response'}});mockApi.respond('POST','/api/evidence/request',{json:{status:200,duration_ms:12}});
  const main=await visit(page,'mcp?tab=evidence');await main.getByRole('button',{name:'GET https://example.com/a?b=%2f'}).click();await page.getByRole('button',{name:'编辑并重发'}).click();expect(mockApi.calls('POST','/api/evidence/request')).toHaveLength(0);await page.getByRole('button',{name:'发送一次'}).click();
  await expect.poll(()=>mockApi.calls('POST','/api/evidence/request').length).toBe(1);expect(mockApi.calls('POST','/api/evidence/request')[0].body).toMatchObject({method:'GET',url:'https://example.com/a?b=%2f',headers:{},replay_of:'fixture-evidence'});
 });
 test('backup UI requires manual offline restore and never applies on upload',async({page})=>{
  const main=await visit(page,'settings?section=backup');await expect(main.getByText(/当前页面只验证备份/)).toBeVisible();await expect(main.getByRole('button',{name:'上传并校验备份'})).toBeDisabled();
 });
});
