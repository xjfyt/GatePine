// Positions are in percent. Bars occupy equal-width slots, while line plots
// place the first and last samples directly on their respective plot edges.
export function position(index: number, length: number, bars: boolean) {
  if (length < 2) return 50
  return bars ? 100 * (index + .5) / length : 100 * index / (length - 1)
}

export function sampleAt(ratio: number, length: number, bars: boolean) {
  const index = bars ? Math.floor(ratio * length) : Math.round(ratio * (length - 1))
  return Math.min(length - 1, Math.max(0, index))
}

export function minuteTicks(length: number, width: number, bars: boolean) {
  if (length < 2) return length > 0 ? [0] : []
  // Allow room for HH:mm, including when a sparse series would round two
  // neighboring ticks to positions less than one label width apart.
  const last = length - 1
  const spacing = Math.max(1, Math.ceil(46 * (bars ? length : last) / Math.max(width, 1)))
  const intervals = Math.min(6, Math.max(1, Math.floor(last / spacing)))
  return Array.from({ length:intervals + 1 }, (_, i) => Math.round(i * last / intervals))
}

// Four equal intervals. Request and traffic axes use integral counts or bytes.
export function axisStep(peak:number, fractional:boolean) {
  const precision = fractional ? 100 : 1
  const target = Math.max(1, peak * precision / 4)
  const unit = 10 ** Math.floor(Math.log10(target))
  const step = [1, 1.25, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10]
    .find(n => n * unit >= target && Number.isInteger(n * unit))
  return (step ?? 10) * unit / precision
}
