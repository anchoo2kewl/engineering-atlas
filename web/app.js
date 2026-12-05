'use strict';
const $ = s => document.querySelector(s);
const h = v => String(v ?? '').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const fmt = v => Number(v||0).toLocaleString();
const short = v => String(v||'').slice(0,12);
const date = v => { if(v===null||v===undefined||v==='')return 'Date not recorded';const d=new Date(v);return Number.isNaN(d.getTime())?'Date not recorded':d.toLocaleDateString(undefined,{year:'numeric',month:'short',day:'numeric'}); };
const demo=location.pathname==='/demo';
let fixture,summary,viewer,tab='overview',project='',targets=new Map(),scenarios=[],renderId=0,releaseOffset=0,searchId=0,targetRevision=null;
const ns='http://www.w3.org/2000/svg';
function message(e){$('#error').textContent=e.message||String(e);$('#error').classList.remove('hidden');}
async function api(path,options={}){
 if(demo)return demoApi(path,options);
 const pin=summary&&!['/api/me','/api/summary','/api/revisions','/auth/logout'].includes(path.split('?')[0])&&!path.includes('revision=')?{'x-atlas-revision':summary.revision}:{};
 const response=await fetch(path,{...options,headers:{...pin,'Content-Type':'application/json',...(options.method?{'x-atlas-csrf':viewer?.csrf||''}:{}),...options.headers}});
 if(response.status===401){location.assign('/auth/login');throw new Error('Sign-in required');}
 if(!response.ok){if(response.status===404&&(path.startsWith('/api/node/')||path.startsWith('/api/source/')))throw new Error('This record is not in the selected capture. Choose another source.');throw new Error((await response.text()).slice(0,400));}
 return response.status===204?null:response.json();
}
function fixtureSummary(){const kinds={};fixture.nodes.forEach(n=>kinds[n.kind]=(kinds[n.kind]||0)+1);return {...fixture,revision:'demo-v1',nodes:fixture.nodes.length,edges:fixture.edges.length,kinds,projects:fixture.nodes.filter(n=>n.kind==='project')};}
async function demoApi(path,options){
 const u=new URL(path,location.origin),p=u.pathname,q=u.searchParams;
 if(['/api/brief','/api/changes','/api/question'].includes(p)){const r=await fetch('/demo/'+p.slice(5)+u.search);if(!r.ok)throw new Error('Demo context unavailable');return r.json();}
 if(p==='/api/me')return {member:{name:'Demo visitor',email:'Synthetic workspace',admin:false},csrf:''};
 if(p==='/api/summary')return fixtureSummary();
 if(p.startsWith('/api/source/'))return{available:false,reason:'The synthetic demo contains example evidence, not a real source checkout.'};
 if(p.startsWith('/api/node/')){let id=decodeURIComponent(p.slice(10));const n=fixture.nodes.find(n=>n.id===id);return{node:n,edges:fixture.edges.filter(e=>e.from===id||e.to===id),human:{card:{id,title:n?.label,summary:n?.description,target:n?.properties.sources?.[0]||id,note:'A synthetic example with linked source records.',sources:(n?.properties.sources||[]).map(s=>({id:s,title:fixture.nodes.find(v=>v.id===s)?.label||s}))},connections:[]}};}
 if(p==='/api/subgraph'){
  let nodes=fixture.nodes.filter(n=>!['release'].includes(n.kind));
  if(q.get('node')){const id=q.get('node'),ids=new Set([id]);fixture.edges.forEach(e=>{if(e.from===id)ids.add(e.to);if(e.to===id)ids.add(e.from);});nodes=fixture.nodes.filter(n=>ids.has(n.id));}
  const ids=new Set(nodes.map(n=>n.id));return{nodes,edges:fixture.edges.filter(e=>ids.has(e.from)&&ids.has(e.to)),bounded:true};
 }
 if(p==='/api/nodes'||p==='/api/evidence'){let nodes=fixture.nodes.filter(n=>(!q.get('q')||(n.label+' '+n.description+' '+n.kind).toLowerCase().includes(q.get('q').toLowerCase()))&&(!q.get('kind')||n.kind===q.get('kind')));return{nodes,total:nodes.length,revision:'demo-v1'};}
 if(p==='/api/milestones')return{nodes:fixture.nodes.filter(n=>n.kind==='release').reverse(),total:3};
 if(p==='/api/revisions')return{revisions:[{id:'demo-v1',title:fixture.title,captured_at:fixture.captured_at,nodes:fixture.nodes.length,edges:fixture.edges.length,synthetic:true}]};
 if(p==='/api/scenarios'&&!options.method)return{scenarios};
 if(p==='/api/scenarios'){
  const proposal=JSON.parse(options.body),seen=new Set(proposal.targets),queue=proposal.targets.map(id=>({id,path:[]})),effects=[];
  while(queue.length){const {id,path}=queue.shift();for(const e of fixture.edges){let target;if(['calls','depends_on','reads','tests','consumes','deployed_on'].includes(e.kind)&&e.to===id)target=e.from;if(['writes','publishes','implements'].includes(e.kind)&&e.from===id)target=e.to;if(target&&!seen.has(target)&&path.length<8){seen.add(target);const next=[...path,e.id];effects.push({node:target,path:next,reason:e.kind});queue.push({id:target,path:next});}}}
  const s={id:'demo-'+Date.now(),proposal,effects,status:'predicted; no experiment executed',actor:'Demo visitor'};scenarios.unshift(s);return s;
 }
 if(p==='/api/export')return fixture;
 throw new Error('This action is available in a company workspace.');
}
const descriptions={overview:['YOUR PRODUCT, CONNECTED','Product overview','A versioned map of the system and the evidence behind it.'],architecture:['EXPLORE THE SYSTEM','Architecture map','Select a project, inspect a node, and follow its source relationships.'],releases:['HOW THE PRODUCT EVOLVED','Release milestones','Published releases, Git tags, milestones, and deployment evidence.'],evidence:['FOLLOW THE SOURCE','Search evidence','Search code elements, documents, configuration, and product history.'],scenarios:['EXPLORE BEFORE YOU CHANGE','Change scenarios','Trace possible effects from a fixed knowledge baseline.'],history:['A BASELINE YOU CAN RETURN TO','Snapshot history','Compare captures and restore an earlier knowledge snapshot.'],connect:['YOUR MODEL, YOUR HARNESS','Connect your agent','Create a read-only Atlas key for your own model.']};
function panel(title,body,subtitle='',action=''){return `<section class="panel"><div class="panel-head"><div><h2>${h(title)}</h2>${subtitle?`<p>${h(subtitle)}</p>`:''}</div>${action}</div>${body}</section>`;}
function results(nodes,revision=summary.revision){return nodes.length?nodes.map(n=>`<button class="result" data-node="${h(n.id)}" data-revision="${h(revision)}"><span class="kind">${h(n.kind)}</span><span class="result-main"><strong>${h(n.label)}</strong><p>${h(n.evidence.source)} · ${h(n.description.slice(0,160))}</p></span></button>`).join(''):'<div class="empty">No matching evidence. Try another name or project.</div>';}
async function show(next=tab){
 if(!summary)return;
 if(next!==tab)releaseOffset=0;tab=next;humanQuestionPack=null;const run=++renderId;$('#error').classList.add('hidden');$('#view').classList.add('loading');
 applyViewMode();
 const [eyebrow,title,description]=(viewMode==='human'?humanDescriptions:descriptions)[tab];$('#section-eyebrow').textContent=eyebrow;$('#page-title').textContent=title;$('#page-description').textContent=description;
 $$('#tabs button').forEach(b=>b.classList.toggle('active',b.dataset.tab===tab));
 const url=new URL(location.href);url.searchParams.set('view',tab);url.searchParams.set('mode',viewMode);history.replaceState(null,'',url);
 try{
  let html='';
  if(viewMode==='human'||tab==='connect'){html=await humanPage(tab);}
  else if(tab==='overview'){
   const releases=(summary.kinds.release||0)+(summary.kinds.milestone||0);
   html=`<div class="stats">${[['Projects',summary.projects.length,'Persistent source maps'],['Knowledge nodes',summary.nodes,'Versioned evidence'],['Relationships',summary.edges,'Inspectable connections'],['Release milestones',releases,'Tags, releases, and plans']].map(([l,v,t])=>`<div class="stat"><p>${h(l)}</p><strong>${fmt(v)}</strong><small>${h(t)}</small></div>`).join('')}</div>`;
   html+=`<div class="two-column">${panel('Connected projects',`<div class="panel-body project-cards">${summary.projects.map(p=>`<button class="project-card" data-project="${h(p.evidence.source)}"><small>PROJECT MAP</small><h3>${h(p.label)}</h3><p>${h(p.description)}</p><span class="metric-inline">${h(short(p.properties.commit||p.evidence.revision))} · Inspect architecture</span></button>`).join('')||'<p class="muted">No project records were captured.</p>'}</div>`,'Choose a project to explore its Graphify map.')}${panel('Capture status',`<div class="panel-body"><div class="facts"><dt>Captured</dt><dd>${h(date(summary.captured_at))}</dd><dt>Baseline</dt><dd><code>${h(short(summary.revision))}</code></dd><dt>Search</dt><dd>Tantivy BM25</dd><dt>Source maps</dt><dd>Graphify + Git</dd><dt>Access</dt><dd>${demo?'Public synthetic example':'Active company members'}</dd></div><p class="muted">Maps retain source versions. A source relationship does not prove runtime behavior.</p></div>`)}</div>`;
   html+=panel('Known gaps and source limits',`<div class="panel-body">${summary.gaps.map(g=>`<div class="gap"><b>${h(g.scope)}</b>${h(g.description)}</div>`).join('')}</div>`,'Missing evidence is part of the map.');
  }else if(tab==='architecture'){
   html=panel('Project architecture',`<div class="graph-toolbar"><button class="button small" id="reset-graph">Reset view</button><span>Click a node to inspect it. Use “Expand connections” to follow the map.</span></div><div id="graph" class="graph-canvas" aria-label="Interactive architecture graph"></div><div class="graph-legend"><span>Source-backed and inferred connections</span><span>Bounded view · up to 120 nodes</span></div>`,'A scoped view of the current knowledge baseline.');
  }else if(tab==='releases'){
   releaseOffset=0;html=await releaseHtml();
  }else if(tab==='evidence'){
   html=`<form id="search-form" class="search-row"><input id="search" name="q" aria-label="Search product knowledge" placeholder="Search a service, symbol, release, or decision…" maxlength="1000" autocomplete="off"><select id="kind" aria-label="Evidence type"><option value="">All evidence types</option>${Object.keys(summary.kinds).sort().map(k=>`<option>${h(k)}</option>`).join('')}</select><button class="button primary">Search</button></form>${panel('Source evidence','<div id="search-results"></div>','Results retain their source revision and analyzer.')}<div class="notice">The evidence API works without a model. Connect a read-only personal token to your tools.${demo?'': ' <button class="text-button" id="create-token">Create a seven-day API token</button>'}</div>${demo?'':'<div id="api-tokens"></div>'}`;
  }else if(tab==='scenarios'){
   const rows=await api('/api/scenarios');
   html=`<div class="notice">Impact analysis predicts possible effects through typed dependencies. It does not execute tests, deploy code, or prove runtime outcomes.</div><div class="two-column">${panel('Propose a change',`<div class="panel-body"><div id="selected-targets" class="selected-targets">${targetHtml()}</div><p class="muted">Add targets from the evidence inspector.</p><form id="scenario-form" class="form-grid"><label>Scenario name<input id="scenario-title" required maxlength="200" placeholder="Introduce customer-defined retention"></label><label>Requirements and assumptions<textarea id="scenario-requirements" maxlength="16000" placeholder="What changes, and which constraints must hold?"></textarea></label><button class="button primary">Analyze possible impact</button></form></div>`,'Baseline '+short(targetRevision||summary.revision))}${panel('Saved scenarios',`<div id="scenario-list">${scenarioRows(rows.scenarios)}</div>`,'Predictions remain attached to their original baseline.')}</div><div id="scenario-effects"></div>`;
  }else if(tab==='history'){
   const rows=await api('/api/revisions');
   html=`<div class="notice">Snapshot rollback changes the knowledge baseline only. It does not roll back the source product or a production deployment.</div>${panel('Recorded snapshots',rows.revisions.map(r=>`<article class="history-item"><h3>${h(r.title)}</h3><p>${h(date(r.captured_at))} · ${fmt(r.nodes)} nodes · ${fmt(r.edges)} relationships ${r.id===summary.revision?'· Active baseline':''}</p><code>${h(r.id)}</code><div class="actions">${r.id!==summary.revision&&!demo?`<button class="button small" data-compare="${h(r.id)}">Compare with active</button>${viewer?.member.admin?`<button class="button small" data-activate="${h(r.id)}">Activate snapshot</button>`:''}`:''}<button class="button small" id="export-graph">Export active graph</button></div></article>`).join(''),'Immutable captures with source evidence.')}<div id="comparison"></div>`;
  }
  if(run!==renderId)return;
  $('#view').innerHTML=html;
  if(tab==='architecture'&&viewMode==='agent')await loadGraph();
  if(tab==='evidence'&&viewMode==='agent'){await search();if(!demo)await tokenList();}
  if(tab==='connect'&&!demo)await tokenList();
 }catch(e){if(run===renderId)message(e);}finally{if(run===renderId)$('#view').classList.remove('loading');}
}
function $$(s){return [...document.querySelectorAll(s)];}
async function tokenList(){const r=await api('/api/tokens');if($('#api-tokens'))$('#api-tokens').innerHTML=panel('Your active agent keys',r.tokens.map((t,i)=>`<div class="history-item"><b>Agent key ${i+1}</b><p>Created ${h(date(t.created_at*1000))}. Expires ${h(date(t.expires*1000))}.</p><button class="button small" data-revoke-token="${h(t.id)}">Revoke this key</button></div>`).join('')||'<p class="empty">You have no active agent keys.</p>');}
function targetHtml(){return targets.size?[...targets].map(([id,label])=>`<button class="chip" data-remove-target="${h(id)}">${h(label)} ×</button>`).join(''):'<span class="muted">No change targets selected</span>';}
function scenarioRows(rows){scenarios=rows;return rows.length?rows.slice().reverse().map(s=>`<button class="result" data-scenario="${h(s.id)}"><span class="result-main"><strong>${h(s.proposal.title)}</strong><p>${fmt(s.effects.length)} possible effects${viewMode==='agent'?' · baseline '+h(short(s.proposal.base)):''}</p></span></button>`).join(''):'<p class="empty">Select a component and create the first scenario.</p>';}
async function releaseHtml(){const r=await api('/api/milestones?'+new URLSearchParams({project,offset:releaseOffset,limit:100}));return panel('Product release history',`<div class="count-note">${fmt(r.total)} records · showing ${fmt(releaseOffset+1)}–${fmt(Math.min(releaseOffset+100,r.total))}. A milestone or tag does not imply production deployment.</div><div class="timeline">${r.nodes.map(n=>`<article class="release"><time>${h(date(n.properties.date))}</time><div><span class="kind">${h(n.kind)} · ${h(n.properties.release_type||'source')}</span><h3><button class="text-button" data-node="${h(n.id)}">${h(n.label)}</button></h3><p>${h(n.description)}</p><span class="metric-inline">${h(n.evidence.source)} · ${h(n.properties.state||n.plane)}</span></div></article>`).join('')||'<p class="empty">No release records for this project.</p>'}</div>${r.total>releaseOffset+100?'<div class="panel-body"><button id="next-releases" class="button small">Next 100 records</button></div>':''}`,'Every record links to its source evidence.');}
async function search(){const request=++searchId;const q=$('#search')?.value||'',kind=$('#kind')?.value||'';const at=renderId;const r=await api('/api/nodes?'+new URLSearchParams({q,kind,project,limit:100}));if(at!==renderId||request!==searchId)return;$('#search-results').innerHTML=results(r.nodes)+`<div class="count-note">${fmt(r.nodes.length)} displayed results${q?' · Search uses up to 100 ranked candidates':''}. Narrow the query or select a type to inspect more.</div>`;}
async function inspect(id,revision=summary.revision){
 if(viewMode==='human'){try{return await inspectHuman(id,revision);}catch(e){message(e);return;}}
 try{const {node:n,edges}=await api('/api/node/'+encodeURIComponent(id)+'?revision='+encodeURIComponent(revision));if(!n)throw new Error('Evidence not found');
  $('#detail-body').innerHTML=`<span class="kind">${h(n.kind)}</span><h2>${h(n.label)}</h2><pre>${h(n.description)}</pre><dl class="facts">${[['Project',n.evidence.source],['Plane',n.plane],['Basis',n.basis],['Analyzer',n.evidence.analyzer],['Revision',n.evidence.revision],['Location',n.evidence.locator],['SHA-256',n.evidence.digest]].map(([k,v])=>`<dt>${h(k)}</dt><dd>${h(v)}</dd>`).join('')}</dl>${Object.keys(n.properties).length?`<details><summary>Source properties</summary><pre>${h(JSON.stringify(n.properties,null,2))}</pre></details>`:''}<p class="muted">${fmt(edges.length)} connections shown, up to 200.</p><div class="actions"><button class="button primary" data-expand="${h(n.id)}" data-revision="${h(revision)}">Expand connections</button><button class="button secondary" data-source="${h(n.id)}" data-revision="${h(revision)}">Read source excerpt</button><button class="button secondary" data-target="${h(n.id)}" data-revision="${h(revision)}" data-label="${h(n.label)}">Add to scenario</button></div><div id="source-excerpt"></div><div class="actions">${edges.slice(0,20).map(e=>`<button class="chip" data-node="${h(e.from===id?e.to:e.from)}" data-revision="${h(revision)}">${h(e.kind)} · ${h(short(e.from===id?e.to:e.from))}</button>`).join('')}</div>`;
  if(!$('#detail').open)$('#detail').showModal();
 }catch(e){message(e);}
}
async function loadGraph(id,revision=summary.revision){
 const params={project,limit:70,revision};if(id)params.node=id;
 const r=await api('/api/subgraph?'+new URLSearchParams(params));
 const holder=$('#graph');if(!holder)return;
 holder.replaceChildren();if(!r.nodes.length){holder.innerHTML='<p class="empty">No map nodes match this view. Search for a code element and expand its connections.</p>';return;}
 const svg=document.createElementNS(ns,'svg');const cols=3,w=980,nodeW=270,rowH=90,rows=Math.ceil(r.nodes.length/cols),height=Math.max(440,rows*rowH+50);svg.setAttribute('viewBox',`0 0 ${w} ${height}`);svg.setAttribute('width','100%');svg.setAttribute('height',String(height));svg.setAttribute('role','group');svg.setAttribute('aria-label','Architecture nodes and relationships');
 const positions=new Map();r.nodes.forEach((n,i)=>positions.set(n.id,{x:30+(i%cols)*320,y:30+Math.floor(i/cols)*rowH}));
 for(const e of r.edges){const a=positions.get(e.from),b=positions.get(e.to);if(!a||!b)continue;const path=document.createElementNS(ns,'path');path.setAttribute('class','graph-edge');path.setAttribute('d',`M${a.x+nodeW/2} ${a.y+56} C${a.x+nodeW/2} ${a.y+95},${b.x+nodeW/2} ${b.y-25},${b.x+nodeW/2} ${b.y}`);const title=document.createElementNS(ns,'title');title.textContent=e.kind;path.append(title);svg.append(path);}
 for(const n of r.nodes){const p=positions.get(n.id),g=document.createElementNS(ns,'g');g.setAttribute('class','graph-node');g.setAttribute('transform',`translate(${p.x} ${p.y})`);g.setAttribute('tabindex','0');g.setAttribute('role','button');g.setAttribute('aria-label',`${n.kind}: ${n.label}`);const rect=document.createElementNS(ns,'rect');rect.setAttribute('width',String(nodeW));rect.setAttribute('height','58');g.append(rect);const kind=document.createElementNS(ns,'text');kind.setAttribute('x','14');kind.setAttribute('y','20');kind.setAttribute('class','graph-kind');kind.textContent=n.kind.toUpperCase()+' · '+n.basis.toUpperCase();g.append(kind);const label=document.createElementNS(ns,'text');label.setAttribute('x','14');label.setAttribute('y','42');label.textContent=n.label.length>32?n.label.slice(0,30)+'…':n.label;g.append(label);const title=document.createElementNS(ns,'title');title.textContent=n.label;g.append(title);g.addEventListener('click',()=>inspect(n.id,revision));g.addEventListener('keydown',e=>{if(e.key==='Enter'||e.key===' '){e.preventDefault();inspect(n.id,revision);}});svg.append(g);}
 const note=document.createElement('div');note.className='count-note';note.textContent=(revision===summary.revision?'Current':'Historical')+' snapshot '+short(revision)+' · '+r.nodes.length+' nodes in this view';holder.append(note,svg);
}
async function effectView(s){if(viewMode==='human')return humanEffects(s);const g=demo?fixture:null;const lookup=new Map(g?.nodes.map(n=>[n.id,n])||[]);$('#scenario-effects').innerHTML=panel('Possible effects',`<div class="notice">${h(s.status)}. Baseline ${h(short(s.proposal.base))}. ${s.truncated?'Traversal reached its safety bound.':''}</div>${s.effects.map(e=>`<button class="result" data-node="${h(e.node)}" data-revision="${h(s.proposal.base)}"><span class="result-main"><strong>${h(lookup.get(e.node)?.label||short(e.node))}</strong><p>${h(e.reason)} · ${e.path.length} relationship${e.path.length===1?'':'s'} in the evidence path</p><p>${h(e.path.join(' / '))}</p></span></button>`).join('')||'<p class="empty">No downstream effects were derived. Check relation coverage before interpreting this as no impact.</p>'}`);}
$('#tabs').addEventListener('click',e=>{const b=e.target.closest('[data-tab]');if(b)show(b.dataset.tab);});
$('#project').addEventListener('change',()=>{project=$('#project').value;releaseOffset=0;show();});
$('#close-detail').addEventListener('click',()=>$('#detail').close());
$('#detail').addEventListener('close',()=>{if($('#agent-key'))$('#detail-body').replaceChildren();});
document.addEventListener('submit',async e=>{
 if(e.target.id==='search-form'){e.preventDefault();try{await search();}catch(x){message(x);}}
 if(e.target.id==='scenario-form'){e.preventDefault();if(!targets.size){message(new Error('Select at least one target through the evidence inspector.'));return;}
  const b=e.target.querySelector('button');b.disabled=true;
  try{const s=await api('/api/scenarios',{method:'POST',body:JSON.stringify({base:targetRevision||summary.revision,title:$('#scenario-title').value,requirements:$('#scenario-requirements').value,targets:[...targets.keys()]})});const rows=await api('/api/scenarios');$('#scenario-list').innerHTML=scenarioRows(rows.scenarios);await effectView(s);}catch(x){message(x);}finally{b.disabled=false;}
 }
});
document.addEventListener('click',async e=>{
 const b=e.target.closest('button');if(!b)return;
 try{
  if(b.dataset.source){const r=await api('/api/source/'+encodeURIComponent(b.dataset.source)+'?revision='+encodeURIComponent(b.dataset.revision||summary.revision));$('#source-excerpt').innerHTML=r.available?`<h3>Source excerpt</h3><p class="muted">${h(r.source.label)} · ${r.source.properties.redacted_lines||0} redacted lines · ${r.source.properties.truncated_lines||0} truncated lines</p><pre>${h(r.source.description)}</pre>`:`<p class="notice">${h(r.reason)}</p>`;}
  if(b.dataset.node)await inspect(b.dataset.node,b.dataset.revision||summary.revision);
  if(b.dataset.project){releaseOffset=0;project=b.dataset.project;$('#project').value=project;await show('architecture');}
  if(b.dataset.expand){$('#detail').close();if(tab!=='architecture')await show('architecture');await loadGraph(b.dataset.expand,b.dataset.revision||summary.revision);}
  if(b.dataset.target){if(targetRevision&&targetRevision!==b.dataset.revision)targets.clear();targetRevision=b.dataset.revision;targets.set(b.dataset.target,b.dataset.label);$('#detail').close();await show('scenarios');}
  if(b.dataset.removeTarget){targets.delete(b.dataset.removeTarget);$('#selected-targets').innerHTML=targetHtml();}
  if(b.dataset.scenario){const s=scenarios.find(s=>s.id===b.dataset.scenario);if(s)await effectView(s);}
  if(b.id==='reset-graph')await loadGraph();
  if(b.id==='next-releases'){releaseOffset+=100;$('#view').innerHTML=await releaseHtml();}
  if(b.dataset.revokeToken){await api('/api/tokens/'+b.dataset.revokeToken+'/revoke',{method:'POST'});await tokenList();}
  if(b.id==='create-token'){const r=await api('/api/token',{method:'POST'});$('#detail-body').innerHTML=`<h2>Your Atlas API key</h2><p>Copy this key into your own agent harness. It can read company knowledge until ${h(date(r.expires*1000))}.</p><label>Personal Atlas key<input id="agent-key" class="copy-value" type="password" readonly value="${h(r.token)}" autocomplete="off"></label><div class="actions"><button class="button primary" id="copy-agent-key">Copy key</button><button class="button secondary" id="show-agent-key">Show key</button></div><p class="muted">This value is shown once. Atlas does not need your model provider key. Revoke this key from Connect your agent when you no longer need it.</p>`;$('#detail').showModal();await tokenList();}
  if(b.id==='export-graph'){const a=document.createElement('a');a.href=demo?'/demo/graph':'/api/export?revision='+encodeURIComponent(summary.revision);a.download=demo?'atlas-demo.json':'atlas-snapshot.json.zst';a.click();}
  if(b.dataset.compare){const r=await api('/api/diff?base='+encodeURIComponent(b.dataset.compare));$('#comparison').innerHTML=panel('Snapshot comparison',`<div class="panel-body"><p>${fmt(r.counts.added)} added · ${fmt(r.counts.removed)} removed · ${fmt(r.counts.changed)} changed nodes · ${fmt(r.counts.edges_added)} added, ${fmt(r.counts.edges_removed)} removed, ${fmt(r.counts.edges_changed)} changed relationships</p></div>`+results([...r.added,...r.changed],r.candidate)+results(r.removed,r.base),'First 100 records in each group.');}
  if(b.dataset.activate){if(!confirm('Activate this knowledge snapshot? This does not change the source product.'))return;await api('/api/activate/'+b.dataset.activate,{method:'POST'});targets.clear();targetRevision=null;await initialize();await show('history');}
 }catch(x){message(x);}
});
$('#logout').addEventListener('click',async()=>{try{await api('/auth/logout',{method:'POST'});location.assign('/');}catch(e){message(e);}});
function renderProfile(){
 const m=viewer.member;$('#profile').innerHTML=`${m.picture?`<img class="avatar" src="${h(m.picture)}" alt="">`:`<span class="avatar">${h(m.name?.slice(0,1)||'A')}</span>`}<span>${h(m.name)}<br><small>${h(m.email)}</small></span>`;
}
async function refreshIdentity(){if(demo||document.visibilityState!=='visible')return;try{viewer=await api('/api/me');renderProfile();}catch(e){message(e);}}
setInterval(refreshIdentity,60000);
document.addEventListener('visibilitychange',refreshIdentity);
async function initialize(){
 if(demo&&!fixture){const r=await fetch('/demo/graph');if(!r.ok)throw new Error('Demo unavailable');fixture=await r.json();}
 viewer=await api('/api/me');summary=await api('/api/summary');
 $('#workspace-name').textContent=summary.title;$('#mode').textContent=demo?'Synthetic demo':'Company workspace';$('#revision').textContent='BASELINE '+short(summary.revision)+' · '+date(summary.captured_at);
 $('#project').innerHTML='<option value="">All projects</option>'+summary.projects.map(p=>`<option value="${h(p.evidence.source)}">${h(p.label)}</option>`).join('');$('#project').value=project;
 renderProfile();
 $('#logout').classList.toggle('hidden',demo);$('#sign-in').classList.toggle('hidden',!demo);
 if(demo){$('#banner').textContent='PUBLIC DEMO · Orbit is a synthetic product. This workspace contains no company architecture data.';$('#banner').classList.remove('hidden');}
}
bindHumanView();
initialize().then(async()=>{applyViewMode();const params=new URL(location.href).searchParams;await show(params.get('view') in descriptions?params.get('view'):'overview');if(params.get('record'))await inspect(params.get('record'),params.get('revision')||summary.revision);}).catch(message);
