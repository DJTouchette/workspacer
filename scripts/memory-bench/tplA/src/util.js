export function clampQuantity(x) {
  return x < 0 ? 0 : x > 999 ? 999 : x;
}
