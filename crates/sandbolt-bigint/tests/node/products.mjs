// Run `node products.mjs > products.txt` to write the digests. The test in
// tests/node.rs generates the same operands from the same seed and compares
// the digests of Sandbolt's products with these.

const MASK = (1n << 64n) - 1n;
const COUNT = 3000;
const SIZES = [
  1, 2, 3, 7, 8, 15, 16, 17, 23, 24, 25, 31, 32, 33, 39, 40, 41, 47, 48, 49, 63, 64, 65, 79,
  80, 81, 95, 96, 97, 127, 128, 129, 191, 192, 193, 255, 256, 257, 383, 384, 385, 511, 512,
  513, 767, 1000, 1023, 1024, 1025, 1500, 2047, 2048, 2049,
];

let state = 0x9e3779b97f4a7c15n;
function next() {
  state ^= (state << 13n) & MASK;
  state ^= state >> 7n;
  state ^= (state << 17n) & MASK;
  return state;
}
const below = (n) => Number(next() % BigInt(n));

function value(limbs) {
  const shape = below(4);
  const words = [];
  for (let i = 0; i < limbs; i++) {
    if (shape <= 1) words.push(next());
    else if (shape === 2) words.push(MASK);
    else words.push(below(4) === 0 ? 1n << BigInt(below(64)) : 0n);
  }
  if (words[limbs - 1] === 0n) words[limbs - 1] = 1n;
  const negative = below(2) === 0;
  const hex = words.reverse().map((w) => w.toString(16).padStart(16, '0')).join('');
  const magnitude = BigInt('0x' + hex);
  return negative ? -magnitude : magnitude;
}

function fnv1a(text) {
  let hash = 0xcbf29ce484222325n;
  for (let i = 0; i < text.length; i++) {
    hash ^= BigInt(text.charCodeAt(i));
    hash = (hash * 0x100000001b3n) & MASK;
  }
  return hash.toString(16).padStart(16, '0');
}

console.log(`# ${COUNT} products from products.mjs, Node ${process.version}`);
for (let i = 0; i < COUNT; i++) {
  const square = below(4) === 0;
  const a = value(SIZES[below(SIZES.length)]);
  const b = square ? a : value(SIZES[below(SIZES.length)]);
  console.log(fnv1a((a * b).toString(16)));
}
