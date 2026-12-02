// Fade sections in once. Content is only hidden after this script marks the page with `js`, so
// without scripts, without IntersectionObserver or with reduced motion everything just shows.
(function () {
  var items = document.querySelectorAll(".reveal");
  var reduce = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (reduce || !("IntersectionObserver" in window)) return;
  document.documentElement.classList.add("js");
  var io = new IntersectionObserver(function (entries) {
    entries.forEach(function (entry) {
      if (entry.isIntersecting) {
        entry.target.classList.add("in");
        io.unobserve(entry.target);
      }
    });
  }, { rootMargin: "0px 0px -8% 0px", threshold: 0.08 });
  items.forEach(function (el) { io.observe(el); });
})();

// Pointer spotlight on cards: CSS reads --mx/--my, so no layout work happens here.
(function () {
  if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce), (hover: none)").matches) return;
  document.querySelectorAll(".card, .step").forEach(function (el) {
    el.addEventListener("pointermove", function (e) {
      var r = el.getBoundingClientRect();
      el.style.setProperty("--mx", (e.clientX - r.left) + "px");
      el.style.setProperty("--my", (e.clientY - r.top) + "px");
    });
  });
})();

// Illustrative rate in the segment panel: a gentle random walk, only while it is on screen.
(function () {
  var el = document.getElementById("live-rate");
  if (!el || (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches)) return;
  var rate = 94.2, timer = null;
  function tick() {
    rate = Math.min(118, Math.max(72, rate + (Math.random() - 0.48) * 6));
    el.textContent = rate.toFixed(1);
  }
  function setRunning(on) {
    if (on && !timer) timer = setInterval(tick, 450);
    if (!on && timer) { clearInterval(timer); timer = null; }
  }
  if ("IntersectionObserver" in window) {
    new IntersectionObserver(function (entries) { setRunning(entries[0].isIntersecting); }).observe(el);
  } else {
    setRunning(true);
  }
})();
