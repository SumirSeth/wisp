// Shared by every page: download links that follow the newest release, and
// the drifting lines behind the page.

// Download links and version, from the latest GitHub release. The answer is
// kept for the visit, so moving between pages costs no extra request.
;(async () => {
  let release
  try {
    release = JSON.parse(sessionStorage.getItem('wisp-release'))
  } catch {}
  if (!release) {
    try {
      const response = await fetch('https://api.github.com/repos/SumirSeth/wisp/releases/latest')
      if (!response.ok) return
      const latest = await response.json()
      const exe = latest.assets.find(a => a.name.endsWith('.exe'))
      if (!exe) return
      release = { version: latest.tag_name.replace(/^v/, ''), url: exe.browser_download_url, size: exe.size }
      sessionStorage.setItem('wisp-release', JSON.stringify(release))
    } catch { return }
  }
  document.querySelectorAll('[data-download]').forEach(a => { a.href = release.url })
  document.querySelectorAll('[data-version]').forEach(e => { e.textContent = release.version })
  document.querySelectorAll('[data-size]').forEach(e => { e.textContent = (release.size / 1e6).toFixed(1) + ' MB' })
})()

// Faint contour lines that drift like smoke and part around the pointer.
;(() => {
  const canvas = document.createElement('canvas')
  canvas.className = 'drift'
  canvas.setAttribute('aria-hidden', 'true')
  document.body.prepend(canvas)
  const ctx = canvas.getContext('2d')
  const still = matchMedia('(prefers-reduced-motion: reduce)')
  const pointer = { x: -1e4, y: -1e4, tx: -1e4, ty: -1e4 }
  let width, height, frame

  function size() {
    const dpr = Math.min(devicePixelRatio || 1, 2)
    width = innerWidth
    height = innerHeight
    canvas.width = width * dpr
    canvas.height = height * dpr
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
  }

  function draw(time) {
    const t = time / 1000
    pointer.x += (pointer.tx - pointer.x) * .08
    pointer.y += (pointer.ty - pointer.y) * .08
    ctx.clearRect(0, 0, width, height)
    ctx.lineWidth = 1
    const gap = 38
    const step = 14
    for (let row = -2, n = Math.ceil(height / gap) + 2; row < n; row++) {
      const base = row * gap
      // Each line darkens and fades slowly, out of step with its neighbours.
      ctx.strokeStyle = `rgba(13, 13, 13, ${.035 + .03 * Math.sin(row * .7 + t * .2) ** 2})`
      ctx.beginPath()
      for (let x = -step; x <= width + step; x += step) {
        let y = base
          + Math.sin(x * .0042 + row * .32 + t * .23) * 20
          + Math.sin(x * .0011 - row * .11 + t * .11) * 42
        const dx = x - pointer.x
        const dy = y - pointer.y
        const d2 = dx * dx + dy * dy
        y += (dy >= 0 ? 1 : -1) * 34 * Math.exp(-d2 / 16000)
        x === -step ? ctx.moveTo(x, y) : ctx.lineTo(x, y)
      }
      ctx.stroke()
    }
    if (!still.matches) frame = requestAnimationFrame(draw)
  }

  function start() {
    cancelAnimationFrame(frame)
    frame = requestAnimationFrame(draw)
  }

  size()
  start()
  addEventListener('resize', () => { size(); start() })
  addEventListener('pointermove', e => { pointer.tx = e.clientX; pointer.ty = e.clientY }, { passive: true })
  document.addEventListener('pointerleave', () => { pointer.tx = pointer.ty = -1e4 })
  document.addEventListener('visibilitychange', () => document.hidden ? cancelAnimationFrame(frame) : start())
  still.addEventListener('change', start)
})()
