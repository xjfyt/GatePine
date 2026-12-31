<script setup lang="ts">
// Generate a fixed, resolution-independent silhouette. No network fonts or assets.
let seed = 931
function rand(){
  seed = (Math.imul(1664525,seed) + 1013904223) >>> 0
  return seed / 4294967296
}
const ridges = [
  {color:'#91b9a7',base:493,count:215,size:26},
  {color:'#629888',base:573,count:160,size:72},
  {color:'#356e60',base:667,count:95,size:138},
  {color:'#194f43',base:773,count:60,size:210},
  {color:'#0a382f',base:851,count:42,size:285},
].map(({color,base,size,count},i)=>{
  const hill = (x:number) => Math.round(base+Math.sin(x/144+i*1.84)*(i>1?52:36)+Math.sin(x/56+i*2)*7)
  const path=Array.from({length:94},(_,n)=>'L'+n*8+' '+hill(n*8)).join('')
  const trees = Array.from({length:count},(_,n)=>{
    const x=Math.round(n/count*760-24+rand()*size/12)
    const height=Math.round((rand()*.65+.35)*size)
    return 'translate('+x+' '+(hill(x)+5)+') scale('+(height/100*(.65+rand()*.65)).toFixed(2)+' '+height/100+')'
  })
  return {color,trees,path:'M0 920'+path+'L744 920Z'}
})
</script>

<template>
  <svg class="gp-grove" viewBox="0 0 720 900" preserveAspectRatio="xMidYMid slice" aria-hidden="true">
    <defs>
      <linearGradient id="gpDawn" x2="0" y2="1">
        <stop stop-color="#0d453c"/><stop offset=".28" stop-color="#498576"/>
        <stop offset=".52" stop-color="#d9dfbb"/><stop offset="1" stop-color="#f3e4c9"/>
      </linearGradient>
      <linearGradient id="gpMist" x2="0" y2="1">
        <stop stop-color="#d5dfc1" stop-opacity="0"/><stop offset="1" stop-color="#d5dfc1" stop-opacity=".68"/>
      </linearGradient>
      <path id="gpFir" d="M0-100 -3-84 -2-85 -6-77 -3-78 -9-67 -6-68 -12-58 -8-59 -14-49 -10-51 -16-41 -11-43 -19-33 -14-33 -22-23 -15-25 -24-14 -2-17 -2 3 2 3 2-17 22-14 16-25 21-22 13-34 19-32 12-44 16-41 9-53 14-49 7-62 10-59 5-71 7-69 3-80 5-78Z"/>
      <pattern id="gpDots" width="27" height="27" patternUnits="userSpaceOnUse"><circle cx="4" cy="4" r=".95" fill="#f2ffe7" opacity=".23"/></pattern>
    </defs>
    <rect width="720" height="900" fill="url(#gpDawn)"/>
    <rect width="720" height="396" fill="url(#gpDots)"/>
    <circle cx="488" cy="356" r="75" fill="#fff2c5"/>
    <g stroke="#faf1cb" opacity=".44" fill="none">
      <circle v-for="r in [101,149,213]" :key="r" cx="488" cy="356" :r="r"/>
    </g>
    <g fill="#fff9cd">
      <circle cx="387" cy="356" r="4"/><circle cx="488" cy="207" r="3.5"/><circle cx="672.46" cy="249.5" r="5"/>
    </g>
    <path d="M0 439 128 344 166 355 251 287 323 352 358 344 459 419 615 348 674 360 720 336V551H0Z" fill="#6a988a"/>
    <path d="M0 439 128 344 166 355 251 287 186 379 132 389 93 443Z" fill="#477e70"/>
    <path d="M0 344 103 397 135 382 261 460 435 426 565 453 720 397V570H0Z" fill="#457566"/>
    <rect y="296" width="720" height="295" fill="url(#gpMist)"/>
    <g v-for="(ridge,i) in ridges" :key="ridge.color" :fill="ridge.color">
      <path :d="ridge.path"/>
      <use v-for="(t,n) in ridge.trees" :key="n" :transform="t" href="#gpFir"/>
      <rect v-if="i<3" width="720" height="180" :y="457+i*95" fill="url(#gpMist)" opacity=".48"/>
    </g>
  </svg>
</template>
