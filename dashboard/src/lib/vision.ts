export function visionCount(modelReason: string): number {
  const count = Number(modelReason?.match(/\bvision images=(\d+)\b(?!\.\d)/)?.[1])
  return Number.isSafeInteger(count) ? count : 0
}
