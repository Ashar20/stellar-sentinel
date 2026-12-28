/* Shared header (Guildhall pattern: dropdown menus on wide screens, a flat link list on narrow ones). */
(function(){
  const GH='https://github.com/Ashar20/stellar-sentinel';
  const M=[
   {label:'Product',links:[['/#how','How it works','Five steps from deposit to slash'],['/try.html','Try the rescue math','Drag the price, press rescue'],['/pitch/','Pitch deck','Eleven slides, arrow keys']]},
   {label:'Proof',links:[['/try.html#evidence','On-chain run','Every transaction, with explorer links',0,'all'],['#','Rescue transaction','The guardian bot repays on Blend',1,'rescue'],['#','Slash transaction','An idle guardian loses stake',1,'slash']]},
   {label:'Code',links:[[GH,'Source on GitHub','Contract, tests, demo script',1],[GH+'/tree/main/agent','Guardian agent','Quotes, policy engine, keeper',1],['/dashboard.html','Guardian ledger','Every event, guardian profit and loss'],['/evidence.json','evidence.json','Machine-readable run record']]}
  ];
  const h=document.getElementById('site-header'); if(!h) return;
  h.className='nav';
  h.innerHTML='<div class="inner"><a href="/" class="brand" aria-label="Sentinel home"><canvas id="logo"></canvas>Sentinel</a>'+
   '<nav aria-label="Main"><ul class="menus">'+M.map(m=>'<li class="menu"><button type="button" class="trigger" aria-haspopup="true">'+m.label+'</button><div class="panel">'+
     m.links.map(l=>'<a href="'+l[0]+'"'+(l[3]?' target="_blank" rel="noopener"':'')+(l[4]?' data-ev="'+l[4]+'"':'')+'><b>'+l[1]+'</b><small>'+l[2]+'</small></a>').join('')+'</div></li>').join('')+'</ul></nav>'+
   '<div class="right"><span class="chip">Testnet</span><a class="btn primary" href="/try.html">Try it</a></div></div>';
  if(window.paint&&window.logo) logo(document.getElementById('logo'));
  fetch('/evidence.json').then(r=>r.json()).then(e=>{
    const b=e.explorer_base, f=(s,k)=>s.find(x=>x.step.includes(k)).tx;
    const set={rescue:b+f(e.run_1_rescue.steps,'keeper rescue'),slash:b+f(e.run_2_slash.steps,'slash the silent'),all:'/try.html#evidence'};
    h.querySelectorAll('[data-ev]').forEach(a=>{a.href=set[a.dataset.ev]; if(a.dataset.ev!=='all'){a.target='_blank';a.rel='noopener'}});
  }).catch(()=>{});
})();
