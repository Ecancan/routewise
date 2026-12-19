import { expect, it } from 'vitest'
import { visionCount } from './vision'

it('reads a positive image count embedded in the model reason', () => {
  expect(visionCount('pool; vision images=12; selected')).toBe(12)
  for (const reason of ['', 'vision images=0', 'vision images=2x', 'revision images=3', 'vision images=1.5']) {
    expect(visionCount(reason)).toBe(0)
  }
})
