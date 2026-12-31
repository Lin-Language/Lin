import type { FeedSpec, TripSpec } from './fixture.ts';

/** A small grid of stations with random routes, change times and walks. */
export function generated(seed: number): FeedSpec {
  const next = (n: number) => (seed = (seed * 48271) % 2147483647) % n;
  const side = 6;
  const name = (x: number, y: number) => `S${x}${y}`;
  const clock = (minutes: number) =>
    `${String(Math.floor(minutes / 60)).padStart(2, '0')}:${String(minutes % 60).padStart(2, '0')}`;
  const trips: TripSpec[] = [];
  const positions: FeedSpec['positions'] = {};
  for (let x = 0; x < side; x++) for (let y = 0; y < side; y++) positions[name(x, y)] = [x, 50 + y];
  for (let route = 0; route < 40; route++) {
    let x = next(side);
    let y = next(side);
    const path = [name(x, y)];
    while (path.length < 3 + next(6)) {
      if (next(2)) x = Math.min(side - 1, Math.max(0, x + (next(2) ? 1 : -1)));
      else y = Math.min(side - 1, Math.max(0, y + (next(2) ? 1 : -1)));
      if (path.at(-1) !== name(x, y)) path.push(name(x, y));
    }
    for (let departure = next(200); departure < 1400; departure += 60 + next(200)) {
      let time = departure;
      trips.push({
        id: `${route}-${departure}`,
        calls: path.map(stop => [stop, clock((time += 3 + next(25))), next(10) ? 0 : 1, next(10) ? 0 : 1]),
      });
    }
  }
  const stops = [...new Set(trips.flatMap(trip => trip.calls.map(([stop]) => stop)))];
  const transfers: FeedSpec['transfers'] = stops.map(stop => [stop, stop, next(6) * 60]);
  for (let walk = 0; walk < 8; walk++) {
    const from = stops[next(stops.length)]!;
    const to = stops[next(stops.length)]!;
    if (from !== to) transfers.push([from, to, 120 + next(900), '05:00', '23:00']);
  }
  return { trips, transfers, positions };
}
