const MODULUS = 1000000007;

/** The check of a whole array, in order. */
export function checksum(values: Iterable<number>): number {
  let hash = 0;
  for (const value of values) hash = mix(hash, value);
  return hash;
}

export function mix(hash: number, value: number): number {
  let residue = value % MODULUS;
  if (residue < 0) residue += MODULUS;
  return (hash * 31 + residue) % MODULUS;
}
