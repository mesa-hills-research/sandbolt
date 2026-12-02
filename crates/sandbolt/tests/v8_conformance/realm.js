// The restricted global view follows Ekuma's d8 Realm shell (0BSD).
(function () {
  const proto = Object.create(Object.prototype);
  const ctor = function () { return this; };
  Object.defineProperty(ctor, 'name', {value: ''});
  ctor.prototype = proto;
  Object.defineProperty(proto, 'constructor', {value: ctor, writable: true, configurable: true});
  Object.setPrototypeOf(globalThis, proto);

  const symbols = new Set(Object.getOwnPropertyNames(Symbol).map(key => Symbol[key])
    .filter(value => typeof value === 'symbol'));
  const known = symbols.has.bind(symbols);
  const {TypeError} = globalThis;
  function deny() { throw new TypeError('no access'); }
  return () => new Proxy(Object.create(null), {
    __proto__: null,
    get(_, key) { if (known(key)) return undefined; return deny(); },
    set: deny,
    has: deny,
    deleteProperty: deny,
    defineProperty: deny,
    getOwnPropertyDescriptor: deny,
    setPrototypeOf: deny,
    preventExtensions: deny,
  });
})()
