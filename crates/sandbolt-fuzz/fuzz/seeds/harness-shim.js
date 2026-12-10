var assert = function (c, m) { if (!c) throw new Error(m); };
assert.sameValue = function (a, b) { if (!Object.is(a, b)) throw new Error('sameValue'); };
assert.notSameValue = function (a, b) { if (Object.is(a, b)) throw new Error('notSameValue'); };
assert.throws = function (E, f) { try { f(); } catch (e) { return; } throw new Error('throws'); };
assert.compareArray = assert.deepEqual = function () {};
var Test262Error = Error, $ERROR = function (m) { throw new Error(m); }, $DONE = function () {};
var compareArray = function () { return true; }, verifyProperty = function () {};
var $262 = {global: globalThis, gc: function () {}, agent: {}, createRealm: function () { return $262; },
  detachArrayBuffer: function (b) { b.transfer(); }, evalScript: function (s) { return (0, eval)(s); }};
var assertEquals = function (a, b) { if (a !== b && !(a !== a && b !== b)) throw new Error('assertEquals'); };
var assertSame = assertEquals, assertTrue = assert, assertFalse = function (c) { assert(!c); };
var assertThrows = function (f) { try { typeof f === 'function' ? f() : eval(f); } catch (e) { return; } throw new Error('assertThrows'); };
var assertDoesNotThrow = function (f) { typeof f === 'function' ? f() : eval(f); };
var assertNotEquals = function () {}, assertNull = function () {}, assertInstanceof = function () {};
var assertArrayEquals = function () {}, assertUnreachable = function () { throw new Error('unreachable'); };
var assertPromiseResult = function (p, f) { return Promise.resolve(p).then(f); };
