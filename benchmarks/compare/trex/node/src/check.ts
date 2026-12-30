const MODULUS = 1000000007;

export function mix(hash: number, value: number): number {
  let residue = value % MODULUS;
  if (residue < 0) residue += MODULUS;
  return (hash * 31 + residue) % MODULUS;
}
