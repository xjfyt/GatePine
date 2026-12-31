<script setup lang="ts">
// Keep the same sky while the status, setup and login forms replace each other.
let seed = 931
function next(){
  seed = (Math.imul(1664525, seed) + 1013904223) >>> 0
  return seed / 4294967296
}
const stars = Array.from({length:380}, () => ({
  x: Math.round(next()*1600), y: Math.round(next()*900),
  r: Number((.5 + next() * 1.35).toFixed(2)), opacity: Number((.32 + next()*.65).toFixed(2)),
}))
const flares = [
  [59,405,6],[186,176,9],[269,358,5],[418,92,5],[607,149,4],[867,63,5],
  [1148,254,6],[1299,104,4],[1445,357,10],[1512,198,5],[1557,603,4],
  [342,495,9],[136,708,5],[476,804,7],[1116,689,6],[1294,503,9],[1429,763,6],
]
const nodes = [[104,519],[282,612],[482,704],[1154,548],[1338,653],[1500,496]]
</script>

<template>
  <div class="sky" aria-hidden="true">
    <svg viewBox="0 0 1600 900" preserveAspectRatio="none" fill="none">
      <defs>
        <radialGradient id="gpStar">
          <stop stop-color="#fff"/><stop offset="1" stop-color="#fff" stop-opacity="0"/>
        </radialGradient>
        <linearGradient id="gpArc" x2="1" y2="0">
          <stop stop-color="#fff" stop-opacity=".24"/><stop offset=".24" stop-color="#fff" stop-opacity=".95"/>
          <stop offset=".5" stop-color="#fff" stop-opacity=".33"/><stop offset=".78" stop-color="#fff"/>
          <stop offset="1" stop-color="#fff" stop-opacity=".4"/>
        </linearGradient>
        <linearGradient id="gpHorizon" x2="0" y2="1">
          <stop stop-color="#fff" stop-opacity=".75"/><stop offset=".08" stop-color="#fff" stop-opacity=".29"/>
          <stop offset=".53" stop-color="#fff" stop-opacity="0"/>
        </linearGradient>
        <path id="gpSpark" fill="currentColor" d="M0-10C1-2 2-1 10 0C2 1 1 2 0 10C-1 2-2 1-10 0C-2-1-1-2 0-10"/>
      </defs>
      <circle v-for="(s,n) in stars" :key="n" :cx="s.x" :cy="s.y" :r="s.r"
        :fill="s.y>340||n%3 ? '#fff' : '#6c9de9'" :opacity="s.opacity"/>
      <g v-for="([x,y,size],i) in flares" :key="i" :transform="'translate('+x+' '+y+') scale('+size/10+')'">
        <circle r="24" fill="url(#gpStar)" opacity=".62"/>
        <use href="#gpSpark" :color="i%3===1||y>400?'#fff':'#7ba8ee'"/>
      </g>
      <ellipse cx="800" cy="1460" rx="1190" ry="790" fill="url(#gpHorizon)" stroke="url(#gpArc)" stroke-width="2"/>
      <g stroke="#fff" stroke-width=".9">
        <ellipse v-for="n in 12" :key="n" :opacity=".54 - n*.039" cx="800" cy="1460" :rx="1190-7*n" :ry="790-9*n"/>
      </g>
      <g stroke="url(#gpArc)" stroke-width="1.2">
        <path d="M-80 425 Q7 478 104 519 C398 646 844 485 1154 548 S1383 701 1680 614"/>
        <path d="M-80 801 Q78 689 282 612 C670 465 904 601 1132 567 Q1355 536 1500 496 L1690 439"/>
        <path d="M-80 571 C188 700 333 711 482 704 S1030 463 1313 416 Q1494 383 1680 320" stroke-dasharray="3 5"/>
        <path d="M-60 380 C447 569 960 753 1338 653 Q1541 597 1690 497" stroke-dasharray="3 5"/>
      </g>
      <g v-for="([x,y],i) in nodes" :key="i" :transform="'translate('+x+' '+y+')'">
        <circle r="30" fill="url(#gpStar)" class="glow" :style="{animationDelay:-i*1.6+'s'}"/>
        <circle r="10" stroke="#fff" opacity=".76"/>
        <circle r="5" stroke="#fff" stroke-width="2.4" fill="#6699f6"/>
      </g>
    </svg>
  </div>
</template>

<style scoped>
.sky{
  position:absolute;inset:0;overflow:hidden;pointer-events:none;
  background:radial-gradient(ellipse at 50% 13%,#fff 2%,#ffffff66 45%,transparent 72%),
    radial-gradient(ellipse at 15% 82%,#bceaff88,transparent 45%),
    radial-gradient(ellipse at 88% 52%,#a1baff5c,transparent 50%),
    linear-gradient(170deg,#e9f2ff,#dfeeff 34%,#bad8ff 61%,#7faefa 100%);
}
.sky svg{position:absolute;width:100%;height:100%;inset:0}
@media(prefers-reduced-motion:no-preference){
  .glow{animation:glow 5s ease-in-out infinite alternate}
  @keyframes glow {from{opacity:.4}to{opacity:1}}
}
@media(max-aspect-ratio:1/1){
  .sky svg{width:140%;left:-20%}
}
@media(max-width:600px){
  .sky svg{width:230%;left:-65%}
}
</style>
