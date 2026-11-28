'use strict';
function count(n) { return n === 0 ? 'count' : count(n - 1); }
function spread(n) { if (n === 0) return 'spread'; return spread(...[n - 1]); }
var o = { m(n) { return n === 0 ? 'method' : this.m(n - 1); } };
var arrow = n => n === 0 ? 'arrow' : arrow(n - 1);
var result = [count(50), spread(50), o.m(50), arrow(50)].join();
