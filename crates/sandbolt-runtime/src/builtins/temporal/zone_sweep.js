// Runs until, since, round and total from days to years around each transition before `endYear`
// of each zone in `zones`, at the transition and one second, 12 hours and 24 hours either side,
// and prints each transition before sweeping it. With `dayJumpsOnly`, it sweeps only the
// transitions where the wall clock's date skips a day or goes back. Every call has to return or
// throw a RangeError. Zones that don't load are counted and left out.
//
// To sweep part of the range, put a line that defines the three names before this file and run
// it with sandbolt-run and a long --deadline-ms, for example with
// `const zones = ['Asia/Gaza'], endYear = 2087, dayJumpsOnly = false;`. An `endYear` of
// Infinity sweeps to the end of Temporal's range in +275760.
const offsets = [-86400, -43200, -1, 0, 1, 43200, 86400];
const units = ['days', 'weeks', 'months', 'years'];
const modes = ['ceil', 'floor', 'expand', 'trunc', 'halfCeil', 'halfFloor', 'halfExpand', 'halfTrunc',
  'halfEven'];
const limit = endYear === Infinity ? null : BigInt(Date.UTC(endYear, 0, 1)) * 1000000n;
let calls = 0;
let thrown = 0;
let swept = 0;
let missing = 0;
let step = 0;

function attempt(call) {
  calls++;
  try {
    return call();
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
    thrown++;
  }
}

function sweep(at) {
  const points = [];
  for (const seconds of offsets) {
    const point = attempt(() => at.add({ seconds }));
    if (point !== undefined) points.push(point);
  }
  for (const from of points) {
    for (const to of points) {
      const roundingMode = modes[step++ % modes.length];
      const exact = attempt(() => from.until(to, { largestUnit: 'hours' }));
      for (const smallestUnit of units) {
        const largestUnit = step % 2 ? smallestUnit : 'years';
        const options = { largestUnit, smallestUnit, roundingMode };
        attempt(() => from.until(to, options));
        attempt(() => from.since(to, options));
        if (exact !== undefined) {
          attempt(() => exact.round({ ...options, relativeTo: from }));
          attempt(() => exact.total({ unit: smallestUnit, relativeTo: from }));
        }
      }
    }
    attempt(() => from.round({ smallestUnit: 'day', roundingMode: modes[step % modes.length] }));
    if (!(from.hoursInDay > 0)) throw new Error(`${from} has ${from.hoursInDay} hours in its day`);
  }
}

for (const zone of zones) {
  let at;
  try {
    at = new Temporal.ZonedDateTime(-8640000000000000000000n, zone).getTimeZoneTransition('next');
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
    missing++;
    continue;
  }
  while (at !== null && (limit === null || at.epochNanoseconds < limit)) {
    const days = at.subtract({ nanoseconds: 1 }).toPlainDate().until(at.toPlainDate()).days;
    if (!dayJumpsOnly || days < 0 || days > 1) {
      swept++;
      print(`${at}`);
      sweep(at);
    }
    at = at.getTimeZoneTransition('next');
  }
}
`${zones.length - missing} zones, ${swept} transitions, ${calls} calls, ${thrown} RangeErrors`;
