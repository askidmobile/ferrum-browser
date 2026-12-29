// The logo and controls stay fixed. Only the landscape follows the pointer.
(() => {
  const scene = document.querySelector('.scene');
  const source = scene.querySelector('.background');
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
  let sun, mountains, foothills;
  let travelX = 0, travelY = 0;

  // Shared ridge lines in the 1672 x 941 day/night artwork, in source pixels.
  // The right-hand crest occludes the sun, including the edge of the old disc.
  const artWidth = 1672, artHeight = 941;
  const skyline = [
    0,585, 18,594, 46,589, 70,570, 92,570, 110,555, 124,553, 161,529, 195,550,
    221,554, 241,573, 251,591, 274,603, 278,610, 299,622, 315,622, 324,631,
    356,648, 384,648, 412,636, 452,659, 481,655, 506,669, 519,685, 553,704,
    585,697, 636,724, 672,717, 692,708, 711,724, 720,725, 726,735, 746,742,
    773,737, 795,750, 826,756, 841,767, 866,758, 890,768, 917,764, 946,758,
    965,765, 980,758, 1009,764, 1033,751, 1047,752, 1075,737, 1098,743,
    1123,732, 1145,743, 1174,746, 1201,737, 1224,743, 1249,742, 1256,736,
    1264,735, 1284,717, 1291,720, 1305,720, 1316,713, 1327,713, 1349,698,
    1357,691, 1369,694, 1382,693, 1397,682, 1404,676, 1410,675, 1424,664,
    1434,652, 1442,655, 1455,640, 1461,640, 1502,597, 1525,600, 1544,583,
    1556,586, 1606,542, 1636,556, 1652,551, 1672,559
  ];
  const slope = [
    0,772, 16,766, 69,766, 125,787, 192,772, 215,791, 228,793, 263,823,
    296,830, 324,851, 342,854, 369,873, 473,899, 582,908, 630,905, 672,907,
    716,914, 816,908, 860,920, 919,916, 957,927, 1040,934, 1096,925, 1140,919,
    1176,903, 1204,904, 1260,893, 1291,884, 1323,866, 1369,853, 1436,846,
    1456,834, 1492,828, 1526,814, 1537,810, 1557,789, 1569,788, 1597,773, 1672,784
  ];

  function layer(name, width, height) {
    const canvas = document.createElement('canvas');
    canvas.className = name;
    canvas.width = width;
    canvas.height = height;
    return canvas;
  }

  function ridge(name, line, top) {
    const canvas = layer(name, artWidth, artHeight - top);
    const c = canvas.getContext('2d');
    if (!c) return null;
    c.beginPath();
    c.moveTo(0, canvas.height);
    for (let i = 0; i < line.length; i += 2) c.lineTo(line[i], line[i + 1] - top);
    c.lineTo(artWidth, canvas.height);
    c.closePath();
    c.clip();
    c.drawImage(source, 0, -top);
    return canvas;
  }

  // Rasterize the masks once. Pointer motion only translates the resulting layers.
  function splitLandscape() {
    const circle = layer('sun', 160, 160);
    const disc = circle.getContext('2d');
    if (!disc) return;
    disc.beginPath();
    disc.arc(80, 80, 80, 0, 2 * Math.PI);
    disc.clip();
    // Sample only unobscured red texture so the whole disc can rise above the peaks.
    disc.drawImage(source, 1283, 621, 100, 66, 0, 0, 160, 160);

    mountains = ridge('mountains', skyline, 520);
    foothills = ridge('foothills', slope, 760);
    if (!mountains || !foothills) return;
    sun = circle;
    scene.appendChild(sun);
    scene.appendChild(mountains);
    scene.appendChild(foothills);
  }

  function place(layer, left, bottom, width, height) {
    layer.style.left = left + 'px';
    layer.style.bottom = bottom + 'px';
    layer.style.width = width + 'px';
    layer.style.height = height + 'px';
  }

  function layoutScene() {
    if (!motionEnabled() || source.naturalWidth !== artWidth || source.naturalHeight !== artHeight) {
      scene.classList.remove('moving');
      return;
    }
    if (!sun) splitLandscape();
    if (!sun) return;
    // Keep 52 pixels per side and 24 below the viewport for the nearest plane.
    const sx = window.innerWidth / (artWidth - 104);
    const sy = Math.min(sx, window.innerHeight / 840);
    travelX = Math.min(62, 46 * sx);
    travelY = Math.min(26, 20 * sy);
    // Extend the mountain plate behind the front slope to hide the original
    // foreground outline even when the layers move apart.
    place(mountains, -52 * sx, -60 * sy, artWidth * sx, 460 * sy);
    place(foothills, -52 * sx, -24 * sy, artWidth * sx, foothills.height * sy);
    const radius = 80 * sy;
    place(sun, (1334 - 52) * sx - radius, 228 * sy - radius,
          2 * radius, 2 * radius);
    scene.classList.add('moving');
  }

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
    translate(sun, Math.round(x * 0.45), Math.round(y * 0.5));
    translate(mountains, Math.round(-x * 0.5), Math.round(-y * 0.5));
    translate(foothills, Math.round(-x), Math.round(-y));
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
    layoutScene();
    if (sun) {
      translate(sun, 0, 0);
      translate(mountains, 0, 0);
      translate(foothills, 0, 0);
    }
  }

  function offset(position, size) {
    const fraction = 2 * position / Math.max(1, size) - 1;
    return Math.max(-1, Math.min(1, fraction));
  }

  source.addEventListener('load', layoutScene);
  window.addEventListener('pointermove', event => {
    if (!motionEnabled() || !sun || event.pointerType === 'touch') return;
    move(offset(event.clientX, window.innerWidth) * travelX,
         offset(event.clientY, window.innerHeight) * travelY);
  });
  document.documentElement.addEventListener('pointerleave', center);
  window.addEventListener('blur', center);
  window.addEventListener('resize', reset);
  document.addEventListener('visibilitychange', reset);
  reduced.addEventListener('change', reset);
  reset();
})();
