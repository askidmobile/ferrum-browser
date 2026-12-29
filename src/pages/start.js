// Only the artwork moves. Keep the form, shortcuts and links at their hit targets.
(() => {
  const scene = document.querySelector('.scene');
  const landscape = document.querySelector('.background');
  const logo = document.querySelector('.logo');
  const image = logo.querySelector('img');
  const shine = logo.querySelector('.shine');
  const dark = document.body.classList.contains('night');
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  const allowMotion = document.body.getAttribute('data-motion') === 'on';
  const motionEnabled = () => allowMotion || !reduced.matches;
  let x = 0, y = 0, targetX = 0, targetY = 0;
  let frame = 0, last = 0;
  let ctx, shineFrame = 0, shineStart = 0;

  // Mask the light with the original wordmark. The first quarter is the F icon.
  function paintShine(center) {
    const w = shine.width, h = shine.height;
    ctx.clearRect(0, 0, w, h);
    ctx.globalCompositeOperation = 'source-over';
    ctx.drawImage(image, 0, 0, w, h);
    ctx.clearRect(0, 0, w / 4, h);
    const light = ctx.createLinearGradient(center - 200, 0, center + 170, h);
    light.addColorStop(0, 'rgba(222,16,62,0)');
    light.addColorStop(0.32, '#de103e');
    light.addColorStop(0.5, dark ? '#ffad92' : '#ff5e51');
    light.addColorStop(0.68, '#f02155');
    light.addColorStop(1, 'rgba(222,16,62,0)');
    ctx.globalCompositeOperation = 'source-in';
    ctx.fillStyle = light;
    ctx.fillRect(0, 0, w, h);
  }

  function sweep(now) {
    if (!shineStart) shineStart = now;
    const phase = (now - shineStart) * Math.PI / 1200;
    paintShine(shine.width * (0.625 - 0.35 * Math.cos(phase)));
    shineFrame = requestAnimationFrame(sweep);
  }

  function stopShine() {
    if (shineFrame) cancelAnimationFrame(shineFrame);
    shineStart = shineFrame = 0;
    if (ctx) ctx.clearRect(0, 0, shine.width, shine.height);
  }

  logo.addEventListener('pointerenter', event => {
    if (event.pointerType === 'touch' || shineFrame) return;
    ctx = shine.getContext('2d');
    if (!ctx) return;
    if (motionEnabled()) shineFrame = requestAnimationFrame(sweep);
    else paintShine(shine.width * 0.625);
  });
  logo.addEventListener('pointerleave', stopShine);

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
    stopShine();
    move(0, 0);
  }

  function reset() {
    stopShine();
    if (frame) cancelAnimationFrame(frame);
    last = frame = 0;
    x = targetX = 0;
    y = targetY = 0;
    translate(landscape, 0, 0);
    translate(logo, 0, 0);
    scene.classList.toggle('moving', motionEnabled());
  }

  // Match the extra space on each edge in start.css, even during a resize.
  function offset(position, size, limit) {
    const fraction = 2 * position / Math.max(1, size) - 1;
    return Math.max(-1, Math.min(1, fraction)) * Math.min(limit, size * 0.024);
  }

  window.addEventListener('pointermove', event => {
    if (!motionEnabled() || event.pointerType === 'touch') return;
    move(offset(event.clientX, window.innerWidth, 32),
         offset(event.clientY, window.innerHeight, 18));
  });
  document.documentElement.addEventListener('pointerleave', center);
  window.addEventListener('blur', center);
  window.addEventListener('resize', reset);
  document.addEventListener('visibilitychange', reset);
  reduced.addEventListener('change', reset);
  reset();
})();
