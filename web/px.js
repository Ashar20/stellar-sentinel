/* Tiny pixel-art helpers in the Guildhall style: flat pastel fills, 1px ink, ordered dither. */
const INK='#26262b', C={mint:'#cfeedd',sky:'#d3e6fb',lilac:'#e2d9f8',peach:'#ffdcc9',butter:'#fbf0bd',rose:'#f9d6e2',panel:'#fffdf8',paper:'#f7f4ec'};
function Grid(w,h,bg){const g=Array.from({length:h},()=>Array(w).fill(bg||null));
  const set=(x,y,c)=>{if(x>=0&&y>=0&&x<w&&y<h)g[y][x]=c};
  return{w,h,g,set,
    rect(x,y,a,b,c){for(let j=y;j<y+b;j++)for(let i=x;i<x+a;i++)set(i,j,c)},
    box(x,y,a,b,fill){this.rect(x,y,a,b,INK);this.rect(x+1,y+1,a-2,b-2,fill)},
    dither(x,y,a,b,c,d=2){for(let j=y;j<y+b;j++)for(let i=x;i<x+a;i++)if(((i+j)%d)===0)set(i,j,c)},
    line(x0,y0,x1,y1,c){const n=Math.max(Math.abs(x1-x0),Math.abs(y1-y0));for(let t=0;t<=n;t++)set(Math.round(x0+(x1-x0)*t/(n||1)),Math.round(y0+(y1-y0)*t/(n||1)),c)}}}
function paint(canvas,grid,scale){canvas.width=grid.w*scale;canvas.height=grid.h*scale;const x=canvas.getContext('2d');
  grid.g.forEach((r,j)=>r.forEach((c,i)=>{if(c){x.fillStyle=c;x.fillRect(i*scale,j*scale,scale,scale)}}))}
const ICON={
  bounded(tone){const g=Grid(16,16,tone);g.box(1,5,14,6,C.panel);g.rect(2,6,8,4,C.mint);g.rect(3,2,1,12,INK);g.rect(12,2,1,12,INK);return g},
  staked(tone){const g=Grid(16,16,tone);[11,8,5].forEach((y,i)=>{g.box(3+(i%2),y,9,4,C.butter)});g.rect(6,6,3,1,INK);return g},
  checkable(tone){const g=Grid(16,16,tone);g.box(2,2,12,12,C.panel);g.line(5,8,7,11,INK);g.line(7,11,11,5,INK);g.line(5,9,7,12,INK);g.line(7,12,11,6,INK);return g},
  keys(tone){const g=Grid(16,16,tone);g.box(2,4,7,7,C.panel);g.rect(4,6,3,3,tone);g.rect(9,7,6,2,INK);g.rect(12,9,2,2,INK);return g},
  owner(tone){const g=Grid(16,16,tone);g.box(5,2,6,6,C.panel);g.box(3,9,10,6,C.panel);return g},
  guardian(tone){const g=Grid(16,16,tone);g.box(3,1,10,11,C.mint);g.box(5,12,6,3,C.mint);g.line(8,4,8,9,INK);g.line(6,6,10,6,INK);return g},
  anyone(tone){const g=Grid(16,16,tone);g.box(2,3,12,10,C.panel);g.rect(4,5,8,1,INK);g.rect(4,8,5,1,INK);g.rect(4,10,7,1,INK);return g},
  shield(tone){const g=Grid(12,12,tone);for(let y=1;y<10;y++){const hw=y<7?5:5-(y-6);g.rect(6-hw,y,hw*2,1,INK);if(hw>1)g.rect(7-hw,y,hw*2-2,1,C.mint)}g.rect(5,10,2,1,INK);return g}
};
function icon(el,name,tone){paint(el,ICON[name](C[tone]),8)}
function hero(canvas){
  const W=64,H=40,g=Grid(W,H,C.butter);
  g.dither(0,0,W,22,C.paper,3);
  // health gauge across the top
  g.box(3,2,58,5,C.panel);g.rect(4,3,19,3,C.rose);g.dither(4,3,19,3,INK,2);g.rect(23,3,8,3,C.butter);g.rect(31,3,29,3,C.mint);g.rect(23,2,1,5,INK);g.rect(31,2,1,5,INK);
  // ground
  g.rect(0,32,W,8,C.lilac);g.dither(0,32,W,8,INK,4);g.rect(0,32,W,1,INK);
  // keep (the loan)
  g.box(30,12,18,20,C.panel);for(let i=0;i<5;i++)g.rect(30+i*4,9,3,3,INK);for(let i=0;i<5;i++)g.rect(31+i*4,10,1,2,C.panel);
  g.box(36,20,6,12,C.sky);g.box(33,15,3,4,C.butter);g.box(43,15,3,4,C.butter);
  // rising water (the price falling)
  g.rect(0,27,W,5,C.sky);g.dither(0,27,W,5,INK,5);g.rect(0,27,W,1,INK);
  for(let x=2;x<W;x+=8)g.rect(x,29,3,1,C.panel);
  // guardian shield in front
  const sx=14,sy=14;for(let y=0;y<16;y++){const hw=y<10?7:7-(y-9);g.rect(sx+7-hw,sy+y,hw*2,1,INK);if(hw>1)g.rect(sx+8-hw,sy+y,hw*2-2,1,C.mint)}
  g.line(sx+7,sy+4,sx+7,sy+11,INK);g.line(sx+4,sy+7,sx+10,sy+7,INK);
  // buffer coins
  for(let i=0;i<3;i++)g.box(52+(i%2)*2,26-i*3,6,3,C.butter);
  paint(canvas,g,10);
}
function logo(canvas){paint(canvas,ICON.shield(null),2)}
