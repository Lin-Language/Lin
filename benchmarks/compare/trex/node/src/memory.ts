export const INF = 2147483647;
export const DAY = 86400;

export const int32 = (length: number) => new Int32Array(new SharedArrayBuffer(length * 4));
export const uint32 = (length: number) => new Uint32Array(new SharedArrayBuffer(length * 4));
export const uint16 = (length: number) => new Uint16Array(new SharedArrayBuffer(length * 2));
export const uint8 = (length: number) => new Uint8Array(new SharedArrayBuffer(length));

export function int32From(values: ArrayLike<number>): Int32Array {
  const array = int32(values.length);
  array.set(values);
  return array;
}

export class IntList {
  data = new Int32Array(1024);
  length = 0;

  push(value: number): void {
    if (this.length === this.data.length) {
      const data = new Int32Array(this.length * 2);
      data.set(this.data);
      this.data = data;
    }
    this.data[this.length++] = value;
  }

  toArray(): Int32Array {
    return this.data.slice(0, this.length);
  }
}
