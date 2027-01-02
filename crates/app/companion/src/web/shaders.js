// PeerParty Companion Screen GPU Renderers:
// 1) WebGPU + WGSL AMD FidelityFX CAS (zero-copy ExternalTexture for WebCodecs VideoFrame!)
// 2) WebGL2 + GLSL ES 3.00 FidelityFX CAS (works everywhere, including plain HTTP & iOS)
// 3) Desynchronized Canvas 2D universal fallback

const WGSL_CAS_SHADER = `
struct Params {
  uvRect: vec4<f32>,
  texel: vec2<f32>,
  sharpness: f32,
  pad: f32,
};
@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var<uniform> u: Params;

struct VsOut {
  @builtin(position) pos: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex fn vs(@builtin(vertex_index) vid: u32) -> VsOut {
  var p = array<vec2<f32>, 4>(
    vec2<f32>(-1.0,  1.0), vec2<f32>( 1.0,  1.0),
    vec2<f32>(-1.0, -1.0), vec2<f32>( 1.0, -1.0)
  );
  var uv = array<vec2<f32>, 4>(
    vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0),
    vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 1.0)
  );
  var out: VsOut;
  out.pos = vec4<f32>(p[vid], 0.0, 1.0);
  out.uv = mix(u.uvRect.xy, u.uvRect.zw, uv[vid]);
  return out;
}

// AMD FidelityFX CAS (Contrast Adaptive Sharpening)
@fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
  if (in.uv.x < 0.0 || in.uv.x > 1.0 || in.uv.y < 0.0 || in.uv.y > 1.0) {
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
  }
  let e = textureSample(tex, samp, in.uv).rgb;
  if (u.sharpness <= 0.005) {
    return vec4<f32>(e, 1.0);
  }
  let t = u.texel;
  let b = textureSample(tex, samp, in.uv + vec2<f32>(0.0, -t.y)).rgb;
  let d = textureSample(tex, samp, in.uv + vec2<f32>(-t.x, 0.0)).rgb;
  let f = textureSample(tex, samp, in.uv + vec2<f32>(t.x, 0.0)).rgb;
  let h = textureSample(tex, samp, in.uv + vec2<f32>(0.0, t.y)).rgb;
  let mn = min(min(b, d), min(f, min(h, e)));
  let mx = max(max(b, d), max(f, max(h, e)));
  let invMx = 1.0 / max(mx, vec3<f32>(1e-4));
  let amp = sqrt(clamp(min(mn, 1.0 - mx) * invMx, vec3<f32>(0.0), vec3<f32>(1.0)));
  let peak = -1.0 / mix(8.0, 5.0, u.sharpness);
  let w = amp * peak;
  let color = clamp((e + (b + d + f + h) * w) / (1.0 + 4.0 * w), vec3<f32>(0.0), vec3<f32>(1.0));
  return vec4<f32>(color, 1.0);
}
`;

const WGSL_EXT_CAS_SHADER = WGSL_CAS_SHADER
  .replace('var tex: texture_2d<f32>;', 'var tex: texture_external;')
  .replaceAll('textureSample(tex, samp,', 'textureSampleBaseClampToEdge(tex, samp,');

function computeUvRect(srcW, srcH, dstW, dstH, fitMode, out) {
  const dst = out || [0, 0, 1, 1];
  if (!srcW || !srcH || !dstW || !dstH || fitMode === 'stretch') {
    dst[0] = 0; dst[1] = 0; dst[2] = 1; dst[3] = 1;
    return dst;
  }
  const srcA = srcW / srcH;
  const dstA = dstW / dstH;
  if (fitMode === 'fill') {
    if (srcA > dstA) {
      const keep = dstA / srcA;
      const m = (1 - keep) * 0.5;
      dst[0] = m; dst[1] = 0; dst[2] = 1 - m; dst[3] = 1;
    } else {
      const keep = srcA / dstA;
      const m = (1 - keep) * 0.5;
      dst[0] = 0; dst[1] = m; dst[2] = 1; dst[3] = 1 - m;
    }
    return dst;
  }
  // Fit: pad UVs outside [0..1] so shader draws crisp letterbox/pillarbox black bars.
  if (srcA > dstA) {
    const pad = (srcA / dstA - 1) * 0.5;
    dst[0] = 0; dst[1] = -pad; dst[2] = 1; dst[3] = 1 + pad;
  } else {
    const pad = (dstA / srcA - 1) * 0.5;
    dst[0] = -pad; dst[1] = 0; dst[2] = 1 + pad; dst[3] = 1;
  }
  return dst;
}

class WebGpuCasRenderer {
  constructor(canvas, device, ctx, format) {
    this.name = 'WebGPU + CAS';
    this.canvas = canvas;
    this.device = device;
    this.ctx = ctx;
    this.format = format;
    this.sampler = device.createSampler({ magFilter: 'linear', minFilter: 'linear' });
    this.ubo = device.createBuffer({ size: 32, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
    this.params = new Float32Array(8);
    this.tex = null;
    this.texW = 0;
    this.texH = 0;
    this.bindGroup = null;

    const mkPipe = (code) => {
      const mod = device.createShaderModule({ code });
      return device.createRenderPipeline({
        layout: 'auto',
        vertex: { module: mod, entryPoint: 'vs' },
        fragment: { module: mod, entryPoint: 'fs', targets: [{ format }] },
        primitive: { topology: 'triangle-strip' },
      });
    };
    this.pipe2d = mkPipe(WGSL_CAS_SHADER);
    this.pipeExt = mkPipe(WGSL_EXT_CAS_SHADER);
    this.extBindGroupLayout = this.pipeExt.getBindGroupLayout(0);
    this._lastSrcW = 0;
    this._lastSrcH = 0;
    this._lastDstW = 0;
    this._lastDstH = 0;
    this._lastSharp = -1;
    this._lastFit = '';
  }

  static async create(canvas, onDeviceLost) {
    if (!navigator.gpu) return null;
    try {
      const adapter = await navigator.gpu.requestAdapter({ powerPreference: 'high-performance' });
      if (!adapter) return null;
      const device = await adapter.requestDevice();
      const ctx = canvas.getContext('webgpu');
      if (!ctx) return null;
      const format = navigator.gpu.getPreferredCanvasFormat();
      ctx.configure({ device, format, alphaMode: 'opaque' });
      const renderer = new WebGpuCasRenderer(canvas, device, ctx, format);
      if (device.lost && typeof onDeviceLost === 'function') {
        device.lost.then((info) => onDeviceLost(info, renderer)).catch(() => {});
      }
      return renderer;
    } catch (_) {
      return null;
    }
  }

  ensureTexture(w, h) {
    if (this.tex && this.texW === w && this.texH === h) return;
    if (this.tex) this.tex.destroy();
    this.texW = w;
    this.texH = h;
    this.tex = this.device.createTexture({
      size: [w, h, 1],
      format: 'rgba8unorm',
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST | GPUTextureUsage.RENDER_ATTACHMENT,
    });
    this.bindGroup = this.device.createBindGroup({
      layout: this.pipe2d.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: this.sampler },
        { binding: 1, resource: this.tex.createView() },
        { binding: 2, resource: { buffer: this.ubo } },
      ],
    });
  }

  draw(source, srcW, srcH, sharpness, fitMode) {
    const dstW = this.canvas.width;
    const dstH = this.canvas.height;
    if (
      srcW !== this._lastSrcW ||
      srcH !== this._lastSrcH ||
      dstW !== this._lastDstW ||
      dstH !== this._lastDstH ||
      sharpness !== this._lastSharp ||
      fitMode !== this._lastFit
    ) {
      this._lastSrcW = srcW;
      this._lastSrcH = srcH;
      this._lastDstW = dstW;
      this._lastDstH = dstH;
      this._lastSharp = sharpness;
      this._lastFit = fitMode;
      const params = this.params;
      computeUvRect(srcW, srcH, dstW, dstH, fitMode, params);
      params[4] = 1 / Math.max(1, srcW);
      params[5] = 1 / Math.max(1, srcH);
      params[6] = sharpness;
      params[7] = 0;
      this.device.queue.writeBuffer(this.ubo, 0, params);
    }

    let pipe = this.pipe2d;
    let bg = this.bindGroup;
    const isVideoLike = (typeof VideoFrame !== 'undefined' && source instanceof VideoFrame) ||
      (source instanceof HTMLVideoElement);
    if (isVideoLike && typeof this.device.importExternalTexture === 'function') {
      try {
        const ext = this.device.importExternalTexture({ source });
        pipe = this.pipeExt;
        bg = this.device.createBindGroup({
          layout: this.extBindGroupLayout,
          entries: [
            { binding: 0, resource: this.sampler },
            { binding: 1, resource: ext },
            { binding: 2, resource: { buffer: this.ubo } },
          ],
        });
      } catch (_) {
        this.ensureTexture(srcW, srcH);
        this.device.queue.copyExternalImageToTexture({ source }, { texture: this.tex }, [srcW, srcH]);
        bg = this.bindGroup;
      }
    } else {
      this.ensureTexture(srcW, srcH);
      this.device.queue.copyExternalImageToTexture({ source }, { texture: this.tex }, [srcW, srcH]);
      bg = this.bindGroup;
    }

    const enc = this.device.createCommandEncoder();
    const pass = enc.beginRenderPass({
      colorAttachments: [{
        view: this.ctx.getCurrentTexture().createView(),
        loadOp: 'clear',
        storeOp: 'store',
        clearValue: { r: 0, g: 0, b: 0, a: 1 },
      }],
    });
    pass.setPipeline(pipe);
    pass.setBindGroup(0, bg);
    pass.draw(4);
    pass.end();
    this.device.queue.submit([enc.finish()]);
  }
}

class WebGl2CasRenderer {
  constructor(canvas, gl) {
    this.name = 'WebGL2 + CAS';
    this.canvas = canvas;
    this.gl = gl;
    const vsSrc = `#version 300 es
      uniform vec4 uUvRect;
      out vec2 vUv;
      void main() {
        vec2 p[4] = vec2[4](vec2(-1,1), vec2(1,1), vec2(-1,-1), vec2(1,-1));
        vec2 t[4] = vec2[4](vec2(0,0), vec2(1,0), vec2(0,1), vec2(1,1));
        gl_Position = vec4(p[gl_VertexID], 0.0, 1.0);
        vUv = mix(uUvRect.xy, uUvRect.zw, t[gl_VertexID]);
      }`;
    const fsSrc = `#version 300 es
      precision highp float;
      uniform sampler2D uTex;
      uniform vec2 uTexel;
      uniform float uSharp;
      in vec2 vUv;
      out vec4 oCol;
      void main() {
        if (vUv.x < 0.0 || vUv.x > 1.0 || vUv.y < 0.0 || vUv.y > 1.0) {
          oCol = vec4(0.0, 0.0, 0.0, 1.0); return;
        }
        vec3 e = texture(uTex, vUv).rgb;
        if (uSharp <= 0.005) { oCol = vec4(e, 1.0); return; }
        vec3 b = texture(uTex, vUv + vec2(0.0, -uTexel.y)).rgb;
        vec3 d = texture(uTex, vUv + vec2(-uTexel.x, 0.0)).rgb;
        vec3 f = texture(uTex, vUv + vec2(uTexel.x, 0.0)).rgb;
        vec3 h = texture(uTex, vUv + vec2(0.0, uTexel.y)).rgb;
        vec3 mn = min(min(b, d), min(f, min(h, e)));
        vec3 mx = max(max(b, d), max(f, max(h, e)));
        vec3 amp = sqrt(clamp(min(mn, 1.0 - mx) / max(mx, vec3(1e-4)), 0.0, 1.0));
        vec3 w = amp * (-1.0 / mix(8.0, 5.0, uSharp));
        oCol = vec4(clamp((e + (b + d + f + h) * w) / (1.0 + 4.0 * w), 0.0, 1.0), 1.0);
      }`;
    const compile = (type, src) => {
      const sh = gl.createShader(type);
      gl.shaderSource(sh, src);
      gl.compileShader(sh);
      if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
        gl.deleteShader(sh);
        return null;
      }
      return sh;
    };
    const vs = compile(gl.VERTEX_SHADER, vsSrc);
    const fs = compile(gl.FRAGMENT_SHADER, fsSrc);
    const prog = gl.createProgram();
    this.ok = false;
    if (vs && fs && prog) {
      gl.attachShader(prog, vs);
      gl.attachShader(prog, fs);
      gl.linkProgram(prog);
      if (gl.getProgramParameter(prog, gl.LINK_STATUS)) {
        this.ok = true;
      }
    }
    if (vs) gl.deleteShader(vs);
    if (fs) gl.deleteShader(fs);
    if (!this.ok) {
      if (prog) gl.deleteProgram(prog);
      this.prog = null;
      this.uUvRect = null;
      this.uTexel = null;
      this.uSharp = null;
      this.tex = null;
      return;
    }
    this.prog = prog;
    this.uUvRect = gl.getUniformLocation(prog, 'uUvRect');
    this.uTexel = gl.getUniformLocation(prog, 'uTexel');
    this.uSharp = gl.getUniformLocation(prog, 'uSharp');
    this.uv = new Float32Array(4);
    this.tex = gl.createTexture();
    this.texW = 0;
    this.texH = 0;
    this._vpW = 0;
    this._vpH = 0;
    this._lastSrcW = 0;
    this._lastSrcH = 0;
    this._lastSharp = -1;
    this._lastFit = '';
    gl.bindTexture(gl.TEXTURE_2D, this.tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  }

  static create(canvas) {
    const gl = canvas.getContext('webgl2', {
      alpha: false, antialias: false, depth: false, desynchronized: true, powerPreference: 'high-performance',
    });
    if (!gl) return null;
    const r = new WebGl2CasRenderer(canvas, gl);
    return r.ok ? r : null;
  }

  draw(source, srcW, srcH, sharpness, fitMode) {
    const gl = this.gl;
    const cw = this.canvas.width;
    const ch = this.canvas.height;
    const sizeChanged = cw !== this._vpW || ch !== this._vpH;
    const srcChanged = srcW !== this._lastSrcW || srcH !== this._lastSrcH;
    if (sizeChanged) {
      this._vpW = cw;
      this._vpH = ch;
      gl.viewport(0, 0, cw, ch);
    }
    gl.useProgram(this.prog);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.tex);
    if (srcW !== this.texW || srcH !== this.texH) {
      this.texW = srcW;
      this.texH = srcH;
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
    } else {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, source);
    }
    if (srcChanged || sizeChanged || fitMode !== this._lastFit) {
      this._lastFit = fitMode;
      const uv = computeUvRect(srcW, srcH, cw, ch, fitMode, this.uv);
      gl.uniform4f(this.uUvRect, uv[0], uv[1], uv[2], uv[3]);
    }
    if (srcChanged) {
      this._lastSrcW = srcW;
      this._lastSrcH = srcH;
      gl.uniform2f(this.uTexel, 1 / Math.max(1, srcW), 1 / Math.max(1, srcH));
    }
    if (sharpness !== this._lastSharp) {
      this._lastSharp = sharpness;
      gl.uniform1f(this.uSharp, sharpness);
    }
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }
}

class Canvas2dRenderer {
  constructor(canvas, ctx) {
    this.name = 'Canvas 2D';
    this.canvas = canvas;
    this.ctx = ctx;
  }
  static create(canvas) {
    const ctx = canvas.getContext('2d', { alpha: false, desynchronized: true });
    return ctx ? new Canvas2dRenderer(canvas, ctx) : null;
  }
  draw(source, srcW, srcH, _sharpness, fitMode) {
    const cw = this.canvas.width, ch = this.canvas.height;
    this.ctx.fillStyle = '#000';
    this.ctx.fillRect(0, 0, cw, ch);
    if (fitMode === 'stretch') {
      this.ctx.drawImage(source, 0, 0, cw, ch);
      return;
    }
    const scale = fitMode === 'fill' ? Math.max(cw / srcW, ch / srcH) : Math.min(cw / srcW, ch / srcH);
    const dw = srcW * scale, dh = srcH * scale;
    this.ctx.drawImage(source, (cw - dw) * 0.5, (ch - dh) * 0.5, dw, dh);
  }
}

async function createBestRenderer(canvas, onDeviceLost) {
  const gpu = await WebGpuCasRenderer.create(canvas, onDeviceLost);
  if (gpu) return gpu;
  const gl2 = WebGl2CasRenderer.create(canvas);
  if (gl2) return gl2;
  return Canvas2dRenderer.create(canvas);
}
