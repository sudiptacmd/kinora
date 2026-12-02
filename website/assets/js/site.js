(function () {
  var reduce = window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches;
  var rv = document.querySelectorAll('.rv');
  if ('IntersectionObserver' in window && !reduce) {
    var io = new IntersectionObserver(function (es) {
      es.forEach(function (e) { if (e.isIntersecting) { e.target.classList.add('in'); io.unobserve(e.target); } });
    }, { rootMargin: '0px 0px -8% 0px' });
    rv.forEach(function (el) { io.observe(el); });
  } else {
    rv.forEach(function (el) { el.classList.add('in'); });
  }
  document.querySelectorAll('[data-carousel]').forEach(function (c) {
    var t = c.querySelector('.track');
    function step(d) {
      var s = t.querySelector('.slide');
      t.scrollBy({ left: d * (s.getBoundingClientRect().width + 20), behavior: reduce ? 'auto' : 'smooth' });
    }
    c.querySelector('[data-prev]').addEventListener('click', function () { step(-1); });
    c.querySelector('[data-next]').addEventListener('click', function () { step(1); });
  });
})();
