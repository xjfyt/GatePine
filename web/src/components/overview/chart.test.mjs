import assert from 'node:assert/strict'
import test from 'node:test'
import { axisStep, minuteTicks, position, sampleAt } from './chart.ts'

test('line and bar plot labels keep a minimum gap without dropping edge minutes', () => {
  for (const bars of [true,false]) {
    for (const width of [145,205,276,340,520,800]) {
      for(let length=1;length<=60;length++) {
        const ticks=minuteTicks(length,width,bars)
        assert.equal(ticks[0],0)
        assert.equal(ticks.at(-1),length-1)
        let prev=-Infinity
        for (const tick of ticks) {
          const x=position(tick,length,bars)
          assert.ok((x-prev)*width/100 >= 46-1e-8)
          assert.equal(sampleAt(x/100,length,bars),tick)
          prev=x
        }
      }
    }
  }
  assert.deepEqual(minuteTicks(0,300,true),[])
})

test('pointer positions clamp to the window, including when switching mode', () => {
  for (const bars of [true,false]) {
    assert.equal(sampleAt(-0.05,10,bars),0)
    assert.equal(sampleAt(1.05,10,bars),9)
    assert.equal(position(0,1,bars),50)
  }
  assert.equal(sampleAt(.8,10,true),8)
  assert.equal(sampleAt(.8,10,false),7)
})

test('request axes use whole units and the latency axis allows hundredths', () => {
  assert.equal(axisStep(0,false),1)
  assert.equal(axisStep(.05,true),.02)
  assert.equal(axisStep(.6,true),.15)
  for(const count of [1,3,5,9,17,50,431,9000,50100,1e9]){
    assert.ok(axisStep(count,false)*4>=count)
    assert.ok(Number.isInteger(axisStep(count,false)))
  }
})
