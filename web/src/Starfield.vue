<script setup lang="ts">
// A fixed sky, so switching between setup, login and loading never rearranges it.
let seed = 931
function next(){
  seed = (Math.imul(1664525, seed) + 1013904223) >>> 0
  return seed / 4294967296
}
const stars = Array.from({length:320}, () => ({
  x: Math.round(next()*1600), y: Math.round(next()*880),
  r: Number((.45 + next() * 1.4).toFixed(2)), opacity: Number((.35 + next()*.64).toFixed(2)),
}))
const flares = [
  [59,405,6],[186,176,9],[269,358,5],[418,92,5],[607,149,4],[867,63,5],
  [1148,254,6],[1299,104,4],[1445,357,10],[1512,198,5],[1557,603,4],
  [342,495,9],[136,708,5],[476,804,7],[1116,689,6],[1294,503,9],[1429,763,6],
]
const nodes = [[83,621],[321,530],[414,690],[1171,562],[1398,610],[1520,687]]
</script>

<template>
  <div class="sky" aria-hidden="true">
    <svg viewBox="0 0 1600 900" preserveAspectRatio="none" fill="none">
      <defs>
        <radialGradient id="gpStar">
          <stop stop-color="#fff"/><stop offset="1" stop-color="#fff" stop-opacity="0"/>
        </radialGradient>
        <linearGradient id="gpWave" x2="0" y2="1">
          <stop stop-color="#fff" stop-opacity=".8"/>
          <stop offset=".96" stop-color="#fff" stop-opacity="0"/>
        </linearGradient>
        <path id="gpSpark" fill="currentColor" d="M0-10C1-2 2-1 10 0C2 1 1 2 0 10C-1 2-2 1-10 0C-2-1-1-2 0-10"/>
      </defs>
      <g>
        <circle v-for="(s,n) in stars" :key="n" :cx="s.x" :cy="s.y" :r="s.r"
          :fill="s.y>400||n%3 ? '#fff' : '#709dea'" :opacity="s.opacity"/>
      </g>
      <g v-for="([x,y,size],i) in flares" :key="i" :transform="'translate('+x+' '+y+') scale('+size/10+')'">
        <circle r="23" fill="url(#gpStar)" opacity=".55"/>
        <use href="#gpSpark" :color="i%3===1||y>400?'#fff':'#85b2f7'"/>
      </g>
      <g stroke="url(#gpWave)" stroke-width="1.1">
        <path d="M-50 692 C340 464 626 463 922 513 S1363 712 1680 501"/>
        <path d="M-20 507 C546 854 1158 251 1650 806"/>
        <path d="M-60 805 C449 583 1153 760 1650 392"/>
      </g>
      <g v-for="([x,y],i) in nodes" :key="i" :transform="'translate('+x+' '+y+')'">
        <circle r="19" fill="url(#gpStar)"/>
        <circle r="9.5" stroke="#fff" opacity=".64"/>
        <circle r="4.5" stroke="#fff" stroke-width="2" fill="#7ca8f5"/>
      </g>
      <g stroke="#fff" stroke-width=".9">
        <path v-for="n in 18" :key="n" :opacity=".58 - n*.022"
          :d="'M-80 '+(675+n*20)+' C320 '+(914-n*4)+' 684 '+(665+n*8)+' 968 '+(708+n*8)+' S1506 '+(850+n*8)+' 1700 '+(594+n*21)"/>
      </g>
    </svg>
  </div>
</template>

<style scoped>
.sky{
  position:absolute;inset:0;overflow:hidden;pointer-events:none;
  background:radial-gradient(ellipse at 50% 32%,#fff 2%,transparent 66%),
    radial-gradient(ellipse at 18% 3%,#edf4ff 0,transparent 48%),
    linear-gradient(174deg,#f5f9ff 4%,#dceaff 46%,#c4dcff 71%,#88b5fb 115%);
}
.sky svg{position:absolute;width:100%;height:100%;inset:0}
@media (max-aspect-ratio:1/1){
  .sky svg{width:140%;left:-20%}
}
@media (max-width:600px){
  .sky svg{width:220%;left:-60%}
}
</style>
