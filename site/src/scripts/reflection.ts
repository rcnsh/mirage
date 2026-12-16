import { Mesh, Program, Renderer, Texture, Triangle } from "ogl";

// The wordmark's reflection, drawn with WebGL: the real word is rendered into a texture mirrored
// at the horizon, and the shader ripples it sideways (more the deeper it is), breaks it into
// drifting bands like the Horizon mark's strips, and fades it out. The CSS reflection stays in the
// page as the fallback and is hidden once this draws.

const vertex = /* glsl */ `
attribute vec2 position;
attribute vec2 uv;
varying vec2 vUv;
void main() {
  vUv = uv;
  gl_Position = vec4(position, 0.0, 1.0);
}
`;

const fragment = /* glsl */ `
precision highp float;
uniform sampler2D tMap;
uniform float uTime;
uniform float uAspect;
uniform vec3 uColor;
uniform float uOpacity;
varying vec2 vUv;

float hash(float n) { return fract(sin(n) * 43758.5453); }

void main() {
  float d = 1.0 - vUv.y;
  float t = uTime;

  float swell = sin(d * 38.0 - t * 1.1) * 0.6 + sin(d * 91.0 + t * 1.7) * 0.4;
  float ripple = swell * (0.0015 + 0.012 * d);

  float rows = 22.0;
  float band = floor(d * rows);
  float drift = (hash(band) - 0.5) * 0.016 * smoothstep(0.12, 0.9, d)
              * (0.6 + 0.4 * sin(t * 0.6 + band * 1.7));

  vec2 st = vec2(vUv.x + (ripple + drift) / uAspect * 3.0, d * (1.0 + 0.02 * sin(t * 0.8)));
  float a = texture2D(tMap, st).a;

  float seam = smoothstep(0.0, 0.18, fract(d * rows)) * smoothstep(1.0, 0.82, fract(d * rows));
  a *= mix(1.0, 0.55 + 0.45 * seam, smoothstep(0.15, 0.7, d));
  a *= 1.0 - smoothstep(0.1, 1.0, d);
  a *= uOpacity;

  gl_FragColor = vec4(uColor * a, a);
}
`;

// The page's --steel (Base.astro), as the shader's RGB.
function steel(): [number, number, number] {
  const hex = getComputedStyle(document.documentElement).getPropertyValue("--steel").trim().replace("#", "");
  const n = parseInt(hex.length === 3 ? [...hex].map((h) => h + h).join("") : hex, 16);
  return Number.isNaN(n) ? [0x5a / 255, 0x78 / 255, 0x94 / 255] : [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
}

export async function mountReflection(word: HTMLElement, horizon: HTMLElement, host: HTMLElement) {
  const motion = matchMedia("(prefers-reduced-motion: reduce)");
  let still = motion.matches;
  const style = getComputedStyle(word);
  const text = word.textContent ?? "";
  await document.fonts.load(`${style.fontWeight} 100px ${style.fontFamily}`);

  let renderer: Renderer;
  try {
    renderer = new Renderer({ dpr: Math.min(devicePixelRatio, 2), alpha: true, premultipliedAlpha: true });
  } catch {
    return;
  }
  const gl = renderer.gl;
  if (!gl) return;
  gl.clearColor(0, 0, 0, 0);
  host.appendChild(gl.canvas);

  const source = document.createElement("canvas");
  const texture = new Texture(gl, { image: source, generateMipmaps: false, flipY: false });
  const program = new Program(gl, {
    vertex,
    fragment,
    transparent: true,
    uniforms: {
      tMap: { value: texture },
      uTime: { value: 0 },
      uAspect: { value: 1 },
      uColor: { value: steel() },
      uOpacity: { value: 0.65 },
    },
  });
  const mesh = new Mesh(gl, { geometry: new Triangle(gl), program });

  // Draws the word into the texture, mirrored at the horizon, matching the live word's metrics.
  // False when there is nothing to draw yet (a zero-size box, no 2D context, unusable metrics).
  const layout = (): boolean => {
    const box = host.getBoundingClientRect();
    if (!box.width || !box.height) return false;
    const dpr = renderer.dpr;
    renderer.setSize(box.width, box.height);
    source.width = Math.round(box.width * dpr);
    source.height = Math.round(box.height * dpr);

    const s = getComputedStyle(word);
    const size = parseFloat(s.fontSize);
    const spacing = parseFloat(s.letterSpacing) || 0;
    const ctx = source.getContext("2d");
    if (!ctx) return false;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, box.width, box.height);
    ctx.font = `${s.fontWeight} ${size}px ${s.fontFamily}`;
    ctx.fillStyle = "#fff";
    ctx.textBaseline = "alphabetic";

    const metrics = ctx.measureText(text);
    const ascent = metrics.fontBoundingBoxAscent;
    const descent = metrics.fontBoundingBoxDescent;
    const lineHeight = parseFloat(s.lineHeight) || size * 0.82;
    const wordBox = word.getBoundingClientRect();
    const baseline = wordBox.top + (lineHeight - (ascent + descent)) / 2 + ascent;
    const hBox = horizon.getBoundingClientRect();
    const axis = hBox.top + hBox.height / 2;
    const mirrored = axis + (axis - baseline) - box.top;
    const x = wordBox.left + parseFloat(s.paddingLeft) - box.left;
    if (!Number.isFinite(mirrored) || !Number.isFinite(x)) return false;

    ctx.save();
    ctx.translate(0, mirrored);
    ctx.scale(1, -1);
    if ("letterSpacing" in ctx) {
      // One run keeps the font's kerning, as the CSS word has it.
      ctx.letterSpacing = `${spacing}px`;
      ctx.fillText(text, x, 0);
    } else {
      let at = x;
      for (const ch of text) {
        ctx.fillText(ch, at, 0);
        at += ctx.measureText(ch).width + spacing;
      }
    }
    ctx.restore();

    texture.image = source;
    texture.needsUpdate = true;
    program.uniforms.uAspect.value = box.width / box.height;
    return true;
  };

  let visible = true;
  let frame = 0;
  let lost = false;
  // One clock for every frame; a still reflection keeps one moment.
  const now = () => (still ? 4000 : performance.now());
  const draw = () => {
    program.uniforms.uTime.value = now() / 1000;
    renderer.render({ scene: mesh });
  };
  const loop = () => {
    draw();
    frame = visible && !still && !lost ? requestAnimationFrame(loop) : 0;
  };
  // The CSS reflection stays visible until this one has drawn, and comes back if it can't.
  const show = (on: boolean) => host.classList.toggle("live", on);

  gl.canvas.addEventListener("webglcontextlost", (e) => {
    e.preventDefault();
    lost = true;
    show(false);
  });
  gl.canvas.addEventListener("webglcontextrestored", () => {
    lost = false;
    texture.needsUpdate = true;
    if (layout()) {
      draw();
      show(true);
    }
    if (!frame && !still) frame = requestAnimationFrame(loop);
  });

  if (layout()) {
    draw();
    show(true);
  }

  new ResizeObserver(() => {
    if (lost) return;
    const ok = layout();
    if (ok) draw();
    show(ok);
  }).observe(host);
  new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    if (visible && !still && !frame && !lost) frame = requestAnimationFrame(loop);
  }).observe(host);

  // Follow the reader's motion setting if it changes while the page is open: stop on one moment,
  // or start moving again.
  motion.addEventListener("change", () => {
    still = motion.matches;
    if (still) {
      if (frame) cancelAnimationFrame(frame);
      frame = 0;
      if (!lost) draw();
    } else if (visible && !frame && !lost) {
      frame = requestAnimationFrame(loop);
    }
  });
}
