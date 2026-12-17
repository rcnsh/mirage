import { gsap } from "gsap";
import { Mesh, Program, Renderer, Texture, Triangle } from "ogl";

// A word's reflection, drawn with WebGL: the real word is rendered into a texture mirrored at the
// horizon, and the shader ripples it sideways (more the deeper it is), breaks it into drifting
// bands like the Horizon mark's strips, and fades it out. The CSS reflection stays in the page as
// the fallback and is hidden once this draws.
//
// The water is the site's one driver: time keeps it moving at rest, and `stir` (scroll speed, set
// by motion/water.ts) roughens it for a moment, then it settles.
// It runs on gsap's ticker, the site's one clock, and only while it is on screen.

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
uniform float uStir;
uniform vec3 uColor;
uniform float uOpacity;
varying vec2 vUv;

float hash(float n) { return fract(sin(n) * 43758.5453); }

void main() {
  float d = 1.0 - vUv.y;
  float t = uTime;
  float stir = 1.0 + 2.6 * uStir;

  float swell = sin(d * 38.0 - t * 1.1) * 0.6 + sin(d * 91.0 + t * 1.7) * 0.4;
  float ripple = swell * (0.0015 + 0.012 * d) * stir;

  float rows = 22.0;
  float band = floor(d * rows);
  float drift = (hash(band) - 0.5) * 0.016 * smoothstep(0.12, 0.9, d)
              * (0.6 + 0.4 * sin(t * 0.6 + band * 1.7)) * stir;

  vec2 st = vec2(vUv.x + (ripple + drift) / uAspect * 3.0, d * (1.0 + 0.02 * sin(t * 0.8)));
  float a = texture2D(tMap, st).a;

  float seam = smoothstep(0.0, 0.18, fract(d * rows)) * smoothstep(1.0, 0.82, fract(d * rows));
  a *= mix(1.0, 0.55 + 0.45 * seam, smoothstep(0.15, 0.7, d));
  a *= 1.0 - smoothstep(0.1, 1.0, d);
  a *= uOpacity;

  gl_FragColor = vec4(uColor * a, a);
}
`;

// The page's --steel (tokens.css), as the shader's RGB.
function steel(): [number, number, number] {
  const hex = getComputedStyle(document.documentElement).getPropertyValue("--steel").trim().replace("#", "");
  const n = parseInt(hex.length === 3 ? [...hex].map((h) => h + h).join("") : hex, 16);
  return Number.isNaN(n) ? [0x5a / 255, 0x78 / 255, 0x94 / 255] : [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
}

export interface Reflection {
  /** Roughen the water, 0 to 1; it eases back by itself. */
  stir(amount: number): void;
  destroy(): void;
}

/**
 * Draws `word`'s reflection about `horizon` into `host`. Resolves to null when WebGL can't start,
 * leaving the CSS reflection in place.
 */
export async function mountReflection(word: HTMLElement, horizon: HTMLElement, host: HTMLElement): Promise<Reflection | null> {
  const motion = matchMedia("(prefers-reduced-motion: reduce)");
  let still = motion.matches;
  const style = getComputedStyle(word);
  const text = word.textContent?.trim() ?? "";
  await document.fonts.load(`${style.fontWeight} 100px ${style.fontFamily}`);
  if (!host.isConnected) return null;

  let renderer: Renderer;
  try {
    renderer = new Renderer({ dpr: Math.min(devicePixelRatio, 2), alpha: true, premultipliedAlpha: true });
  } catch {
    return null;
  }
  const gl = renderer.gl;
  if (!gl) return null;
  gl.clearColor(0, 0, 0, 0);
  gl.canvas.setAttribute("aria-hidden", "true");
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
      uStir: { value: 0 },
      uColor: { value: steel() },
      uOpacity: { value: 0.65 },
    },
  });
  const mesh = new Mesh(gl, { geometry: new Triangle(gl), program });

  // Draws the word into the texture, mirrored at the horizon, matching the live word's metrics.
  // False when there is nothing to draw yet (a zero-size box, no 2D context, unusable metrics).
  const layout = (): boolean => {
    // The page unfolds with scaleY. Size the canvas in layout pixels and undo that scale
    // on the measured distances, so the page scales the word and its reflection together.
    const box = host.getBoundingClientRect();
    const height = parseFloat(getComputedStyle(host).height);
    if (!box.width || !box.height || !height) return false;
    const scaleY = box.height / height;
    const dpr = renderer.dpr;
    renderer.setSize(box.width, height);
    source.width = Math.round(box.width * dpr);
    source.height = Math.round(height * dpr);

    const s = getComputedStyle(word);
    const size = parseFloat(s.fontSize);
    const spacing = parseFloat(s.letterSpacing) || 0;
    const ctx = source.getContext("2d");
    if (!ctx) return false;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, box.width, height);
    ctx.font = `${s.fontWeight} ${size}px ${s.fontFamily}`;
    ctx.fillStyle = "#fff";
    ctx.textBaseline = "alphabetic";

    const metrics = ctx.measureText(text);
    const ascent = metrics.fontBoundingBoxAscent;
    const descent = metrics.fontBoundingBoxDescent;
    const lineHeight = parseFloat(s.lineHeight) || size * 0.82;
    const wordBox = word.getBoundingClientRect();
    const baseline = (wordBox.top - box.top) / scaleY + (lineHeight - (ascent + descent)) / 2 + ascent;
    const hBox = horizon.getBoundingClientRect();
    const axis = (hBox.top + hBox.height / 2 - box.top) / scaleY;
    const mirrored = axis + (axis - baseline);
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
    program.uniforms.uAspect.value = box.width / height;
    return true;
  };

  let visible = true;
  let lost = false;
  let running = false;
  let stir = 0;
  // A still reflection keeps one moment.
  const draw = (time = 4) => {
    program.uniforms.uTime.value = still ? 4 : time;
    program.uniforms.uStir.value = still ? 0 : stir;
    renderer.render({ scene: mesh });
  };
  const tick = (time: number) => {
    stir *= Math.pow(0.965, gsap.ticker.deltaRatio());
    draw(time);
  };
  const sync = () => {
    const want = visible && !still && !lost;
    if (want && !running) gsap.ticker.add(tick);
    if (!want && running) gsap.ticker.remove(tick);
    running = want;
  };
  // The CSS reflection stays visible until this one has drawn, and comes back if it can't.
  const show = (on: boolean) => host.classList.toggle("live", on);

  const onLost = (e: Event) => {
    e.preventDefault();
    lost = true;
    show(false);
    sync();
  };
  const onRestored = () => {
    lost = false;
    texture.needsUpdate = true;
    if (layout()) {
      draw();
      show(true);
    }
    sync();
  };
  gl.canvas.addEventListener("webglcontextlost", onLost);
  gl.canvas.addEventListener("webglcontextrestored", onRestored);

  if (layout()) {
    draw();
    show(true);
  }

  const resize = new ResizeObserver(() => {
    if (lost) return;
    const ok = layout();
    if (ok) draw();
    show(ok);
  });
  resize.observe(host);
  const seen = new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    sync();
  });
  seen.observe(host);

  // Follow the reader's motion setting if it changes while the page is open.
  const onMotion = () => {
    still = motion.matches;
    if (still && !lost) draw();
    sync();
  };
  motion.addEventListener("change", onMotion);
  sync();

  return {
    stir(amount) {
      stir = Math.min(1, Math.max(stir, amount));
    },
    destroy() {
      gsap.ticker.remove(tick);
      running = false;
      resize.disconnect();
      seen.disconnect();
      motion.removeEventListener("change", onMotion);
      gl.canvas.removeEventListener("webglcontextlost", onLost);
      gl.canvas.removeEventListener("webglcontextrestored", onRestored);
      // Free the context now: a browser keeps only a few, and every page makes one.
      gl.getExtension("WEBGL_lose_context")?.loseContext();
      gl.canvas.remove();
      host.classList.remove("live");
    },
  };
}
