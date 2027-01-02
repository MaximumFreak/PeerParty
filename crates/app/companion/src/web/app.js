// PeerParty Companion Screen Main Client:
// - Auto-pairs via URL hash `#t=<token>` (zero typing) or 6-char manual PIN
// - Negotiates best hardware decode path: WebCodecs HEVC -> WebCodecs H.264 -> MSE fMP4 -> Adaptive Tiles
// - Runs NTP-style 4-timestamp clock sync + VR-inspired glass-to-glass latency telemetry & graph
// - Zero-queue frame pacing + instant PLI recovery + Wake Lock + dynamic viewport resize

(async function () {
  let stage = document.getElementById('stage');
  const mseVideo = document.getElementById('mseVideo');
  const pill = document.getElementById('pill');
  const pillDot = document.getElementById('pillDot');
  const pillText = document.getElementById('pillText');
  const drawer = document.getElementById('drawer');
  const overlay = document.getElementById('overlay');
  const statusMsg = document.getElementById('statusMsg');
  const pinBox = document.getElementById('pinBox');
  const pinInput = document.getElementById('pinInput');
  const capChips = document.getElementById('capChips');
  const graphCanvas = document.getElementById('graph');
  const gctx = graphCanvas.getContext('2d');
  const textEncoder = new TextEncoder();
  const textDecoder = new TextDecoder();
  const totalLatencyEl = document.getElementById('totalLatency');
  const legEncEl = document.getElementById('legEnc');
  const legNetEl = document.getElementById('legNet');
  const legDecEl = document.getElementById('legDec');
  const legRenEl = document.getElementById('legRen');
  const pipelineInfoEl = document.getElementById('pipelineInfo');

  // Parse token from URL fragment (#t=...) or query (?t=...) and strip from browser history
  const hashParams = new URLSearchParams((location.hash || '').replace(/^#/, ''));
  const queryParams = new URLSearchParams(location.search);
  let authToken = hashParams.get('t') || queryParams.get('t') || sessionStorage.getItem('pp_tok') || '';
  if (authToken) sessionStorage.setItem('pp_tok', authToken);
  if (location.hash || location.search) {
    try { history.replaceState(null, '', location.pathname); } catch (_) {}
  }

  let input = null;
  let renderer = null;
  let recoveringGpu = false;
  async function handleWebGpuLost(_info, lostRenderer) {
    if (recoveringGpu || renderer !== lostRenderer) return;
    recoveringGpu = true;
    try {
      const recovered = await WebGpuCasRenderer.create(stage, handleWebGpuLost);
      if (recovered) {
        renderer = recovered;
        return;
      }
      // A canvas bound to `webgpu` cannot switch to `webgl2` in-place; swap the node cleanly.
      const fresh = document.createElement('canvas');
      fresh.id = 'stage';
      stage.replaceWith(fresh);
      stage = fresh;
      resizeStage();
      renderer = WebGl2CasRenderer.create(stage) || Canvas2dRenderer.create(stage);
      if (input) input.setCanvas(stage);
      updateHud();
    } finally {
      recoveringGpu = false;
    }
  }
  renderer = await createBestRenderer(stage, handleWebGpuLost);
  let sharpness = 0.55;
  let fitMode = 'fit';
  let qualityPreset = 'balanced';
  let virtualW = 1280, virtualH = 720;
  let ws = null;
  let connected = false;
  let httpsUrl = '';
  let activeCodecLabel = 'Adaptive Tiles';
  let encoderName = '';
  let expectedSeq = 0;

  // Offscreen compositing canvas for dirty-tile delta updates
  const tileCanvas = document.createElement('canvas');
  const tileCtx = tileCanvas.getContext('2d', { alpha: false, desynchronized: true });

  // WebCodecs VideoDecoder state
  let videoDecoder = null;
  let decoderCodec = '';
  let waitingForKey = true;
  let lastPliSentAt = 0;
  let reconnectTimer = null;
  const decodeEnqueuedAt = new Map();

  // MSE low-latency fMP4 state
  let mediaSource = null;
  let sourceBuffer = null;
  let lastMseMediaTime = -1;
  const mseQueue = [];

  // Extract exact `avc1.PPCCLL` codec string from an Annex-B H.264 SPS NAL unit (type 7)
  // so WebCodecs matches NVENC/AMF/QSV output at any profile/level (e.g. 1440p120 Level 5.1).
  function extractAvcCodecFromAnnexB(u8) {
    for (let i = 0; i + 6 < u8.length; i++) {
      if (u8[i] === 0 && u8[i + 1] === 0) {
        let start = -1;
        if (u8[i + 2] === 1) start = i + 3;
        else if (u8[i + 2] === 0 && u8[i + 3] === 1) start = i + 4;
        if (start >= 0 && start + 3 < u8.length) {
          if ((u8[start] & 0x1F) === 7) {
            const hex = (b) => b.toString(16).padStart(2, '0');
            return `avc1.${hex(u8[start + 1])}${hex(u8[start + 2])}${hex(u8[start + 3])}`;
          }
          i = start;
        }
      }
    }
    return null;
  }

  // Probe actual display refresh rate (60 / 90 / 120 / 144 Hz) over 8 rAF intervals
  let detectedHz = 60;
  function probeRefreshHz() {
    return new Promise((resolve) => {
      const times = [];
      let done = false;
      const finish = (hz) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        resolve(hz);
      };
      const timer = setTimeout(() => finish(60), 350);
      const step = (ts) => {
        if (done) return;
        times.push(ts);
        if (times.length >= 9) {
          const diffs = [];
          for (let i = 1; i < times.length; i++) diffs.push(times[i] - times[i - 1]);
          diffs.sort((a, b) => a - b);
          const med = diffs[Math.floor(diffs.length / 2)] || 16.67;
          const raw = Math.round(1000 / Math.max(4, med));
          const snapped = raw >= 132 ? 144 : raw >= 105 ? 120 : raw >= 80 ? 90 : 60;
          finish(snapped);
        } else {
          requestAnimationFrame(step);
        }
      };
      requestAnimationFrame(step);
    });
  }
  detectedHz = await probeRefreshHz();

  // Glass-to-glass telemetry history for VR frame-time graph (fixed ring buffers)
  const HIST_LEN = 78;
  const histEnc = new Float32Array(HIST_LEN);
  const histNet = new Float32Array(HIST_LEN);
  const histDec = new Float32Array(HIST_LEN);
  const histRen = new Float32Array(HIST_LEN);
  let histIdx = 0, histCount = 0, lastGraphAt = 0;
  let rttUs = 0, prevRttUs = 0, jitterUs = 0, encUs = 0, decUs = 0, renUs = 0;
  let framesInSec = 0, lastFpsAt = performance.now(), curFps = 0;
  let bytesInSec = 0, curRxKbps = 0, droppedInWindow = 0;
  let pillHideTimer = null;

  const touchPad = document.getElementById('touchPad');

  // Detect browser capabilities (probe Level 5.1 for 1440p120 first, fallback to Level 4.2/4.0)
  let preferredH264Codec = 'avc1.4d002a';
  let preferredHevcCodec = 'hev1.1.6.L120.90';
  let preferredMseMime = 'video/mp4; codecs="avc1.4d002a"';
  async function probeCapabilities() {
    const mse51 = 'video/mp4; codecs="avc1.4d0033"';
    const mse42 = 'video/mp4; codecs="avc1.4d002a"';
    const hasMse51 = typeof MediaSource !== 'undefined' && MediaSource.isTypeSupported(mse51);
    const hasMse42 = typeof MediaSource !== 'undefined' && MediaSource.isTypeSupported(mse42);
    if (hasMse51) preferredMseMime = mse51;
    const caps = {
      webgpu: renderer?.name?.startsWith('WebGPU') || false,
      webgl2: renderer?.name?.startsWith('WebGL2') || false,
      webcodecs_h264: false,
      webcodecs_hevc: false,
      mse_h264: hasMse51 || hasMse42,
    };
    if (typeof VideoDecoder !== 'undefined' && typeof VideoDecoder.isConfigSupported === 'function') {
      for (const c of ['avc1.4d0033', 'avc1.4d002a']) {
        try {
          const res = await VideoDecoder.isConfigSupported({
            codec: c, hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true,
          });
          if (res.supported) { caps.webcodecs_h264 = true; preferredH264Codec = c; break; }
        } catch (_) {}
      }
      for (const c of ['hev1.1.6.L150.90', 'hev1.1.6.L120.90']) {
        try {
          const res = await VideoDecoder.isConfigSupported({
            codec: c, hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true,
          });
          if (res.supported) { caps.webcodecs_hevc = true; preferredHevcCodec = c; break; }
        } catch (_) {}
      }
    }
    return caps;
  }

  const caps = await probeCapabilities();
  const addChip = (label, ok) => {
    const s = document.createElement('span');
    s.className = 'chip' + (ok ? ' ok' : '');
    s.textContent = label;
    capChips.appendChild(s);
  };
  addChip(renderer ? renderer.name : 'Canvas 2D', !!caps.webgpu || !!caps.webgl2);
  addChip(caps.webcodecs_hevc ? 'WebCodecs HEVC' : caps.webcodecs_h264 ? 'WebCodecs H.264' : caps.mse_h264 ? 'MSE H.264' : 'Delta Tiles', caps.webcodecs_h264 || caps.webcodecs_hevc || caps.mse_h264);
  addChip(window.isSecureContext ? 'Secure Context' : 'HTTP Mode', window.isSecureContext);

  function resizeStage() {
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    stage.width = Math.max(2, Math.round(window.innerWidth * dpr));
    stage.height = Math.max(2, Math.round(window.innerHeight * dpr));
  }
  resizeStage();

  function sendBinary(bytes) {
    if (ws && ws.readyState === WebSocket.OPEN) ws.send(bytes);
  }
  function sendJson(tag, obj) {
    const raw = textEncoder.encode(JSON.stringify(obj));
    const buf = new Uint8Array(1 + raw.length);
    buf[0] = tag; buf.set(raw, 1);
    sendBinary(buf);
  }
  function sendPli(force = false) {
    if (!force && videoDecoder && videoDecoder.state !== 'configured') return;
    const now = performance.now();
    if (!force && now - lastPliSentAt < 350) return;
    lastPliSentAt = now;
    const b = new Uint8Array(5);
    b[0] = 0x13;
    new DataView(b.buffer).setUint32(1, expectedSeq, true);
    sendBinary(b);
  }

  input = new CompanionInput(stage, sendBinary, () => [virtualW, virtualH], () => fitMode);

  function ensureWebCodecs(codecStr) {
    if (videoDecoder && decoderCodec === codecStr && videoDecoder.state === 'configured') return;
    if (videoDecoder) { try { videoDecoder.close(); } catch (_) {} }
    decodeEnqueuedAt.clear();
    decoderCodec = codecStr;
    waitingForKey = true;
    videoDecoder = new VideoDecoder({
      output: (frame) => {
        const tOut = performance.now();
        try {
          const enq = decodeEnqueuedAt.get(frame.timestamp);
          if (enq !== undefined) {
            decUs = Math.max(0, (tOut - enq) * 1000);
            decodeEnqueuedAt.delete(frame.timestamp);
          }
          virtualW = frame.displayWidth || frame.codedWidth || virtualW;
          virtualH = frame.displayHeight || frame.codedHeight || virtualH;
          if (renderer) renderer.draw(frame, virtualW, virtualH, sharpness, fitMode);
          renUs = (performance.now() - tOut) * 1000;
          noteRenderedFrame();
        } catch (_) {
          droppedInWindow++;
        } finally {
          frame.close();
        }
      },
      error: () => {
        waitingForKey = true;
        sendPli();
      },
    });
    videoDecoder.configure({
      codec: codecStr,
      optimizeForLatency: true,
      hardwareAcceleration: 'prefer-hardware',
    });
  }

  // Extract exact `avc1.PPCCLL` MIME type from an fMP4 init segment's `avcC` box so MSE
  // matches High/Baseline/Main profile and level emitted by the hardware encoder.
  function extractMseMimeFromInit(u8) {
    for (let i = 0; i + 8 < u8.length; i++) {
      if (u8[i] === 0x61 && u8[i + 1] === 0x76 && u8[i + 2] === 0x63 && u8[i + 3] === 0x43 && u8[i + 4] === 1) {
        const hex = (b) => b.toString(16).padStart(2, '0');
        const mime = `video/mp4; codecs="avc1.${hex(u8[i + 5])}${hex(u8[i + 6])}${hex(u8[i + 7])}"`;
        if (typeof MediaSource !== 'undefined' && MediaSource.isTypeSupported(mime)) return mime;
        break;
      }
    }
    return preferredMseMime;
  }

  function feedMse(bytes, isInit) {
    if (!mediaSource || isInit) {
      if (mediaSource) { try { URL.revokeObjectURL(mseVideo.src); } catch (_) {} }
      sourceBuffer = null;
      mseQueue.length = 0;
      lastMseMediaTime = -1;
      const mime = isInit ? extractMseMimeFromInit(bytes) : preferredMseMime;
      const ms = new MediaSource();
      mediaSource = ms;
      mseVideo.src = URL.createObjectURL(ms);
      ms.addEventListener('sourceopen', () => {
        if (mediaSource !== ms) return;
        try {
          sourceBuffer = ms.addSourceBuffer(mime);
          sourceBuffer.mode = 'segments';
          sourceBuffer.addEventListener('updateend', flushMse);
          flushMse();
          mseVideo.play().catch(() => {});
        } catch (_) {}
      }, { once: true });
    }
    if (mseQueue.length > 24 && !isInit) {
      mseQueue.length = 0;
      droppedInWindow++;
      sendPli();
      return;
    }
    mseQueue.push(bytes);
    flushMse();
  }

  function flushMse() {
    if (!sourceBuffer || sourceBuffer.updating) return;
    try {
      // Evict old buffered ranges so long sessions never hit QuotaExceededError.
      if (mseVideo.buffered.length > 0) {
        const start = mseVideo.buffered.start(0);
        const end = mseVideo.buffered.end(mseVideo.buffered.length - 1);
        if (end - start > 2.5 && mseVideo.currentTime > start + 1.0) {
          sourceBuffer.remove(start, Math.max(start, end - 1.0));
          return;
        }
        if (end - mseVideo.currentTime > 0.06) mseVideo.currentTime = Math.max(0, end - 0.015);
      }
      if (mseQueue.length === 0) return;
      sourceBuffer.appendBuffer(mseQueue.shift());
    } catch (_) {
      mseQueue.length = 0;
      sendPli();
    }
  }

  // Decode adaptive dirty JPEG tiles into persistent canvas -> GPU CAS pass
  let tileBusy = false;
  const tileJobs = [];
  const tileXs = [];
  const tileYs = [];
  const tileWs = [];
  const tileHs = [];
  async function handleTilePacket(u8, dv, baseOff, w, h) {
    if (tileBusy) { droppedInWindow++; return; }
    tileBusy = true;
    const tDec = performance.now();
    try {
      if (tileCanvas.width !== w || tileCanvas.height !== h) {
        tileCanvas.width = w; tileCanvas.height = h;
      }
      virtualW = w; virtualH = h;
      const endOff = baseOff + u8.byteLength;
      if (baseOff + 2 > endOff) return;
      const count = dv.getUint16(baseOff, true);
      let off = baseOff + 2;
      tileJobs.length = 0;
      tileXs.length = 0;
      tileYs.length = 0;
      tileWs.length = 0;
      tileHs.length = 0;
      for (let i = 0; i < count && off + 12 <= endOff; i++) {
        const tx = dv.getUint16(off, true);
        const ty = dv.getUint16(off + 2, true);
        const tw = dv.getUint16(off + 4, true);
        const th = dv.getUint16(off + 6, true);
        const len = dv.getUint32(off + 8, true);
        off += 12;
        if (off + len > endOff) break;
        const slice = u8.subarray(off - baseOff, off - baseOff + len);
        off += len;
        tileXs.push(tx);
        tileYs.push(ty);
        tileWs.push(tw);
        tileHs.push(th);
        tileJobs.push(createImageBitmap(new Blob([slice], { type: 'image/jpeg' })));
      }
      const decoded = await Promise.all(tileJobs);
      decUs = (performance.now() - tDec) * 1000;
      const tRen = performance.now();
      for (let i = 0; i < decoded.length; i++) {
        const bmp = decoded[i];
        try {
          tileCtx.drawImage(bmp, tileXs[i], tileYs[i], tileWs[i], tileHs[i]);
        } finally {
          bmp.close();
        }
      }
      renderer.draw(tileCanvas, w, h, sharpness, fitMode);
      renUs = (performance.now() - tRen) * 1000;
      noteRenderedFrame();
    } catch (_) {
      droppedInWindow++;
    } finally {
      tileJobs.length = 0;
      tileBusy = false;
    }
  }

  function noteRenderedFrame() {
    framesInSec++;
    const now = performance.now();
    if (now - lastFpsAt >= 500) {
      const dt = (now - lastFpsAt) / 1000;
      curFps = framesInSec / dt;
      curRxKbps = Math.round((bytesInSec * 8) / (dt * 1000));
      framesInSec = 0;
      bytesInSec = 0;
      lastFpsAt = now;
      updateHud();
    }
    histEnc[histIdx] = encUs / 1000;
    histNet[histIdx] = (rttUs * 0.5) / 1000;
    histDec[histIdx] = decUs / 1000;
    histRen[histIdx] = renUs / 1000;
    histIdx = (histIdx + 1) % HIST_LEN;
    if (histCount < HIST_LEN) histCount++;
    if (drawer.classList.contains('open') && now - lastGraphAt >= 80) drawGraph();
  }

  function drawGraph() {
    lastGraphAt = performance.now();
    const w = graphCanvas.width, h = graphCanvas.height;
    gctx.clearRect(0, 0, w, h);
    const maxMs = 33.3;
    const bw = w / HIST_LEN;
    // 16.6ms target line
    const y16 = h - (16.6 / maxMs) * h;
    gctx.strokeStyle = 'rgba(255,255,255,0.14)';
    gctx.beginPath(); gctx.moveTo(0, y16); gctx.lineTo(w, y16); gctx.stroke();
    const start = histCount === HIST_LEN ? histIdx : 0;
    for (let i = 0; i < histCount; i++) {
      const idx = (start + i) % HIST_LEN;
      let y = h;
      const drawSeg = (ms, col) => {
        const sh = Math.min(y, (ms / maxMs) * h);
        if (sh <= 0.2) return;
        gctx.fillStyle = col;
        gctx.fillRect(i * bw, y - sh, Math.max(1.5, bw - 1), sh);
        y -= sh;
      };
      drawSeg(histEnc[idx], '#6366f1');
      drawSeg(histNet[idx], '#38bdf8');
      drawSeg(histDec[idx], '#34d399');
      drawSeg(histRen[idx], '#f59e0b');
    }
  }

  function updateHud() {
    const totalMs = (encUs + rttUs * 0.5 + decUs + renUs) / 1000;
    const mbps = (curRxKbps / 1000).toFixed(1);
    pillText.textContent = `${totalMs.toFixed(1)} ms · ${Math.round(curFps)} fps · ${mbps} Mbps`;
    totalLatencyEl.textContent = `${totalMs.toFixed(1)} ms total`;
    legEncEl.textContent = `Enc ${(encUs / 1000).toFixed(1)}ms`;
    legNetEl.textContent = `Net ${(rttUs * 0.5 / 1000).toFixed(1)}ms`;
    legDecEl.textContent = `Dec ${(decUs / 1000).toFixed(1)}ms`;
    legRenEl.textContent = `Ren ${(renUs / 1000).toFixed(1)}ms`;
    pipelineInfoEl.textContent =
      `${renderer?.name || '2D'} · ${activeCodecLabel} · ${virtualW}×${virtualH}${encoderName ? ' · ' + encoderName : ''}`;
  }

  function handleMessage(buf) {
    const u8 = new Uint8Array(buf);
    if (u8.byteLength < 1) return;
    bytesInSec += u8.byteLength;
    const tag = u8[0];
    const dv = new DataView(buf);

    if (tag === 0x06 && u8.byteLength >= 25) {
      const sentUs = Number(dv.getBigUint64(1, true));
      const hostRecvUs = Number(dv.getBigUint64(9, true));
      const hostSendUs = Number(dv.getBigUint64(17, true));
      const nowUs = Math.round(performance.now() * 1000);
      const serverProcUs = Math.max(0, hostSendUs - hostRecvUs);
      const sample = Math.max(200, (nowUs - sentUs) - serverProcUs);
      jitterUs = jitterUs === 0 ? 0 : jitterUs * 0.8 + Math.abs(sample - prevRttUs) * 0.2;
      prevRttUs = sample;
      rttUs = rttUs === 0 ? sample : rttUs * 0.75 + sample * 0.25;
      return;
    }
    if (tag === 0x07 && u8.byteLength >= 7) {
      input.playRumble(dv.getUint16(1, true), dv.getUint16(3, true), dv.getUint16(5, true));
      return;
    }
    if (tag === 0x08) {
      try {
        const st = JSON.parse(textDecoder.decode(u8.subarray(1)));
        if (st.game_title) document.getElementById('gameTitle').textContent = st.game_title;
        if (st.codec) activeCodecLabel = st.codec;
        if (st.encoder) encoderName = st.encoder;
        if (typeof st.input_enabled === 'boolean') input.enabled = st.input_enabled;
        if (typeof st.https_url === 'string' && st.https_url.startsWith('https://')) {
          httpsUrl = st.https_url;
          document.getElementById('httpsBanner').style.display =
            (!window.isSecureContext && httpsUrl) ? 'flex' : 'none';
        }
        overlay.classList.add('hidden');
        pillDot.className = 'dot live';
        connected = true;
        schedulePillQuiet();
        updateHud();
      } catch (_) {}
      return;
    }

    // Video packets: [tag:1][flags:1][seq:4][cap_us:8][enc_us:4][w:2][h:2][payload...]
    if ((tag === 0x01 || tag === 0x02 || tag === 0x03 || tag === 0x04) && u8.byteLength >= 22) {
      const flags = u8[1];
      const seq = dv.getUint32(2, true);
      encUs = dv.getUint32(14, true);
      const w = dv.getUint16(18, true);
      const h = dv.getUint16(20, true);
      const payload = u8.subarray(22);
      const isKey = (flags & 1) !== 0;
      expectedSeq = seq;

      if (tag === 0x03) {
        handleTilePacket(payload, dv, 22, w, h);
      } else if (tag === 0x04) {
        feedMse(payload, (flags & 2) !== 0);
      } else if (tag === 0x01 || tag === 0x02) {
        // Annex-B HEVC requires `hev1.*` (in-band VPS/SPS/PPS); for H.264 keyframes derive
        // exact `avc1.PPCCLL` from the SPS NAL and persist it for subsequent delta frames.
        if (tag === 0x01 && isKey) {
          const spsCodec = extractAvcCodecFromAnnexB(payload);
          if (spsCodec) preferredH264Codec = spsCodec;
        }
        const codecStr = tag === 0x02 ? preferredHevcCodec : preferredH264Codec;
        ensureWebCodecs(codecStr);
        if (waitingForKey && !isKey) { sendPli(); return; }
        if (videoDecoder.decodeQueueSize > 1 && !isKey) {
          droppedInWindow++;
          waitingForKey = true;
          sendPli();
          return;
        }
        waitingForKey = false;
        const tsUs = seq * Math.round(1_000_000 / Math.max(30, detectedHz));
        if (decodeEnqueuedAt.size > 32) decodeEnqueuedAt.clear();
        decodeEnqueuedAt.set(tsUs, performance.now());
        try {
          videoDecoder.decode(new EncodedVideoChunk({
            type: isKey ? 'key' : 'delta',
            timestamp: tsUs,
            data: payload,
          }));
        } catch (_) {
          decodeEnqueuedAt.delete(tsUs);
          waitingForKey = true;
          sendPli();
        }
      }
    }
  }

  function connect() {
    if (!authToken) {
      overlay.classList.remove('hidden');
      pinBox.style.display = 'flex';
      statusMsg.textContent = 'Enter the 6-character PIN shown in PeerParty (or scan the QR code).';
      pillDot.className = 'dot';
      pillText.textContent = 'Pairing Required';
      return;
    }
    pinBox.style.display = 'none';
    statusMsg.textContent = 'Handshaking with PeerParty host…';
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    ws = new WebSocket(`${proto}//${location.host}/ws`);
    ws.binaryType = 'arraybuffer';
    ws.onopen = () => {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      sendJson(0x10, {
        token: authToken,
        device: detectDeviceName(),
        width: Math.round(window.innerWidth * dpr),
        height: Math.round(window.innerHeight * dpr),
        dpr,
        refresh_hz: detectedHz,
        webcodecs_h264: caps.webcodecs_h264,
        webcodecs_hevc: caps.webcodecs_hevc,
        mse_h264: caps.mse_h264,
        webgpu: caps.webgpu,
        webgl2: caps.webgl2,
        renderer: renderer?.name || 'Canvas 2D',
        quality: qualityPreset,
      });
      requestWakeLock();
    };
    ws.onmessage = (ev) => {
      if (ev.data instanceof ArrayBuffer) handleMessage(ev.data);
    };
    ws.onclose = (ev) => {
      connected = false;
      waitingForKey = true;
      decodeEnqueuedAt.clear();
      if (input) input.releaseAllInputs();
      pillDot.className = 'dot err';
      pillText.textContent = 'Reconnecting…';
      if (ev.code === 4001) {
        authToken = '';
        sessionStorage.removeItem('pp_tok');
        overlay.classList.remove('hidden');
        pinBox.style.display = 'flex';
        statusMsg.textContent = 'Invalid pairing PIN. Please check PeerParty and try again.';
        return;
      }
      overlay.classList.remove('hidden');
      statusMsg.textContent = 'Connection lost — reconnecting automatically…';
      if (!reconnectTimer) {
        reconnectTimer = setTimeout(() => {
          reconnectTimer = null;
          connect();
        }, 1200);
      }
    };
  }

  function detectDeviceName() {
    const ua = navigator.userAgent || '';
    if (/iPad/i.test(ua) || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1)) return 'iPad';
    if (/iPhone/i.test(ua)) return 'iPhone';
    if (/Android/i.test(ua)) return 'Android';
    if (/Macintosh/i.test(ua)) return 'Mac Browser';
    if (/Windows/i.test(ua)) return 'Windows Browser';
    if (/Linux/i.test(ua)) return 'Linux Browser';
    return 'Companion Browser';
  }

  async function requestWakeLock() {
    if (navigator.wakeLock?.request) {
      try { await navigator.wakeLock.request('screen'); } catch (_) {}
    }
  }
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden && connected) requestWakeLock();
  });

  // MSE render pump + gamepad poll loop
  function frameLoop(now) {
    input.pollGamepad(now);
    if (mediaSource && mseVideo.readyState >= 2 && !mseVideo.paused) {
      const vw = mseVideo.videoWidth || virtualW;
      const vh = mseVideo.videoHeight || virtualH;
      if (vw > 0 && vh > 0 && mseVideo.currentTime !== lastMseMediaTime) {
        lastMseMediaTime = mseVideo.currentTime;
        const t0 = performance.now();
        virtualW = vw; virtualH = vh;
        renderer.draw(mseVideo, vw, vh, sharpness, fitMode);
        renUs = (performance.now() - t0) * 1000;
        noteRenderedFrame();
      }
    }
    requestAnimationFrame(frameLoop);
  }
  requestAnimationFrame(frameLoop);

  // Periodic NTP-style clock sync ping + VR ABR telemetry feedback (every 250 ms)
  setInterval(() => {
    if (!connected || !ws || ws.readyState !== WebSocket.OPEN) return;
    const ping = new ArrayBuffer(9);
    const pdv = new DataView(ping);
    pdv.setUint8(0, 0x11);
    pdv.setBigUint64(1, BigInt(Math.round(performance.now() * 1000)), true);
    sendBinary(new Uint8Array(ping));

    const tel = new ArrayBuffer(26);
    const tdv = new DataView(tel);
    tdv.setUint8(0, 0x12);
    tdv.setUint32(1, Math.round(rttUs), true);
    tdv.setUint32(5, Math.round(jitterUs), true);
    tdv.setUint32(9, Math.round(decUs), true);
    tdv.setUint32(13, Math.round(renUs), true);
    tdv.setUint16(17, Math.round(curFps * 10), true);
    tdv.setUint16(19, droppedInWindow, true);
    tdv.setUint8(21, videoDecoder ? Math.min(255, videoDecoder.decodeQueueSize) : 0);
    tdv.setUint32(22, curRxKbps, true);
    droppedInWindow = 0;
    sendBinary(new Uint8Array(tel));
  }, 250);

  function sendViewportResize() {
    if (!connected) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    sendJson(0x17, {
      width: Math.round(window.innerWidth * dpr),
      height: Math.round(window.innerHeight * dpr),
      refresh_hz: detectedHz,
      quality: qualityPreset,
    });
  }

  // Dynamic resize / tablet orientation rotation
  let resizeTimer = null;
  window.addEventListener('resize', () => {
    resizeStage();
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(sendViewportResize, 220);
  });

  // UI interactions
  function schedulePillQuiet() {
    clearTimeout(pillHideTimer);
    pill.classList.remove('quiet');
    pillHideTimer = setTimeout(() => {
      if (!drawer.classList.contains('open')) pill.classList.add('quiet');
    }, 3500);
  }
  const toggleDrawer = () => {
    drawer.classList.toggle('open');
    pill.classList.toggle('open', drawer.classList.contains('open'));
    if (drawer.classList.contains('open')) drawGraph();
    else schedulePillQuiet();
  };
  pill.addEventListener('click', toggleDrawer);
  document.getElementById('closeDrawerBtn').addEventListener('click', toggleDrawer);
  window.addEventListener('keydown', (e) => { if (e.code === 'F9') toggleDrawer(); });

  document.getElementById('casSlider').addEventListener('input', (e) => {
    sharpness = Number(e.target.value) / 100;
    document.getElementById('casVal').textContent = `${e.target.value}%`;
  });
  document.getElementById('presetSeg').addEventListener('click', (e) => {
    const btn = e.target.closest('button');
    if (!btn) return;
    qualityPreset = btn.dataset.val;
    document.querySelectorAll('#presetSeg button').forEach((b) => b.classList.toggle('active', b === btn));
    sendViewportResize();
  });
  document.getElementById('fitSeg').addEventListener('click', (e) => {
    const btn = e.target.closest('button');
    if (!btn) return;
    fitMode = btn.dataset.val;
    document.querySelectorAll('#fitSeg button').forEach((b) => b.classList.toggle('active', b === btn));
  });
  document.getElementById('fsBtn').addEventListener('click', () => {
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    else document.documentElement.requestFullscreen?.().catch(() => {});
  });
  document.getElementById('touchBtn').addEventListener('click', () => {
    touchPad.classList.toggle('visible');
  });
  document.getElementById('ptrLockBtn').addEventListener('click', () => {
    if (stage.requestPointerLock) {
      try { stage.requestPointerLock({ unadjustedMovement: true }); }
      catch (_) { stage.requestPointerLock(); }
    }
  });
  document.getElementById('pliBtn').addEventListener('click', () => sendPli(true));
  document.getElementById('upgradeHttpsBtn').addEventListener('click', () => {
    if (location.host) {
      const hash = authToken ? `#t=${encodeURIComponent(authToken)}` : '';
      location.href = `https://${location.host}/${hash}`;
    } else if (httpsUrl) {
      location.href = httpsUrl;
    }
  });
  document.getElementById('pinConnectBtn').addEventListener('click', () => {
    const v = pinInput.value.trim().toUpperCase();
    if (v.length >= 4) { authToken = v; connect(); }
  });
  pinInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') document.getElementById('pinConnectBtn').click();
  });

  connect();
})();
