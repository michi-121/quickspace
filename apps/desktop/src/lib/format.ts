const UNITS = ['KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB'];

/** Same units as qs-cli: powers of 1024. */
export function bytes(n: number): string {
  if (n < 1024) return `${n} B`;
  let value = n / 1024;
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value.toFixed(value < 10 ? 2 : 1)} ${UNITS[unit]}`;
}

const grouping = new Intl.NumberFormat('en-US');

export function count(n: number): string {
  return grouping.format(n);
}

export function millis(ms: number): string {
  return ms < 10 ? ms.toFixed(1) : ms.toFixed(0);
}
