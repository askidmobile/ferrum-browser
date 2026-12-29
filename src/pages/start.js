// Only the artwork moves. Keep the form, shortcuts and links at their hit targets.
(() => {
  const scene = document.querySelector('.scene');
  const landscape = document.querySelector('.background');
  const logo = document.querySelector('.logo');
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  let x = 0, y = 0, targetX = 0, targetY = 0;
  let frame = 0, last = 0;

  function translate(element, dx, dy) {
    const value = dx || dy ? 'translate(' + dx + 'px,' + dy + 'px)' : '';
    if (element.style.transform !== value) element.style.transform = value;
  }

  function animate(now) {
    // Use elapsed time so the same gesture feels similar at different frame rates.
    const dt = last ? now - last : 16;
    const ease = 1 - Math.exp(-dt / 85);
    x += (targetX - x) * ease;
    y += (targetY - y) * ease;
    if (Math.abs(targetX - x) < 0.25 && Math.abs(targetY - y) < 0.25) {
      x = targetX;
      y = targetY;
      last = frame = 0;
    } else {
      last = now;
      frame = requestAnimationFrame(animate);
    }
    translate(landscape, Math.round(-x), Math.round(-y));
    translate(logo, Math.round(x / 3), Math.round(y / 3));
  }

  function move(dx, dy) {
    targetX = dx;
    targetY = dy;
    if (!frame && (x !== dx || y !== dy)) frame = requestAnimationFrame(animate);
  }

  function center() {
    move(0, 0);
  }

  function reset() {
    if (frame) cancelAnimationFrame(frame);
    last = frame = 0;
    x = targetX = 0;
    y = targetY = 0;
    translate(landscape, 0, 0);
    translate(logo, 0, 0);
    scene.classList.toggle('moving', !reduced.matches);
  }

  // Match the extra space on each edge in start.css, even during a resize.
  function offset(position, size, limit) {
    const fraction = 2 * position / Math.max(1, size) - 1;
    return Math.max(-1, Math.min(1, fraction)) * Math.min(limit, size * 0.012);
  }

  window.addEventListener('pointermove', event => {
    if (reduced.matches || event.pointerType === 'touch') return;
    move(offset(event.clientX, window.innerWidth, 16),
         offset(event.clientY, window.innerHeight, 10));
  });
  document.documentElement.addEventListener('pointerleave', center);
  window.addEventListener('blur', center);
  window.addEventListener('resize', reset);
  document.addEventListener('visibilitychange', reset);
  reduced.addEventListener('change', reset);
  reset();
})();
