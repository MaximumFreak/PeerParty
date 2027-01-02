// PeerParty Companion Screen Input Engine:
// - W3C Gamepad API polling (up to 120/240 Hz) + dual-rumble haptic feedback
// - Glassmorphic multi-touch virtual controller for phones & tablets
// - Keyboard + Mouse + unadjusted Pointer Lock FPS aiming

const DOM_CODE_TO_VK = {
  Backspace: 0x08, Tab: 0x09, Enter: 0x0D, NumpadEnter: 0x0D,
  ShiftLeft: 0xA0, ShiftRight: 0xA1, ControlLeft: 0xA2, ControlRight: 0xA3,
  AltLeft: 0xA4, AltRight: 0xA5, CapsLock: 0x14, Escape: 0x1B, Space: 0x20,
  PageUp: 0x21, PageDown: 0x22, End: 0x23, Home: 0x24,
  ArrowLeft: 0x25, ArrowUp: 0x26, ArrowRight: 0x27, ArrowDown: 0x28,
  Insert: 0x2D, Delete: 0x2E,
  NumpadMultiply: 0x6A, NumpadAdd: 0x6B, NumpadSubtract: 0x6D,
  NumpadDecimal: 0x6E, NumpadDivide: 0x6F, NumLock: 0x90, ScrollLock: 0x91,
  Semicolon: 0xBA, Equal: 0xBB, Comma: 0xBC, Minus: 0xBD, Period: 0xBE, Slash: 0xBF,
  Backquote: 0xC0, BracketLeft: 0xDB, Backslash: 0xDC, BracketRight: 0xDD, Quote: 0xDE,
};
for (let i = 0; i < 26; i++) DOM_CODE_TO_VK['Key' + String.fromCharCode(65 + i)] = 0x41 + i;
for (let i = 0; i < 10; i++) {
  DOM_CODE_TO_VK['Digit' + i] = 0x30 + i;
  DOM_CODE_TO_VK['Numpad' + i] = 0x60 + i;
}
for (let i = 1; i <= 12; i++) DOM_CODE_TO_VK['F' + i] = 0x6F + i;

// Standard W3C Gamepad button index -> XInput bitmask
const W3C_TO_XINPUT = [
  0x1000, // 0: A
  0x2000, // 1: B
  0x4000, // 2: X
  0x8000, // 3: Y
  0x0100, // 4: LB
  0x0200, // 5: RB
  0,      // 6: LT (analog)
  0,      // 7: RT (analog)
  0x0020, // 8: Back / View
  0x0010, // 9: Start / Menu
  0x0040, // 10: LS
  0x0080, // 11: RS
  0x0001, // 12: D-Up
  0x0002, // 13: D-Down
  0x0004, // 14: D-Left
  0x0008, // 15: D-Right
];

class CompanionInput {
  constructor(canvas, sendBinary, getVirtualSize, getFitMode) {
    this.canvas = canvas;
    this.sendBinary = sendBinary;
    this.getVirtualSize = getVirtualSize;
    this.getFitMode = getFitMode || (() => 'fit');
    this.enabled = true;
    this.touchBits = 0;
    this.touchLT = 0;
    this.touchRT = 0;
    this.touchAxes = [0, 0, 0, 0];
    this.hasLastPad = false;
    this.lastBits = 0;
    this.lastLT = 0;
    this.lastRT = 0;
    this.lastLX = 0;
    this.lastLY = 0;
    this.lastRX = 0;
    this.lastRY = 0;
    this.lastPadSent = 0;
    this._padBuf = new Uint8Array(15);
    this._padView = new DataView(this._padBuf.buffer);
    this._padView.setUint8(0, 0x14);
    this._mouseBuf = new Uint8Array(17);
    this._mouseView = new DataView(this._mouseBuf.buffer);
    this._mouseView.setUint8(0, 0x15);
    this._keyBuf = new Uint8Array(4);
    this._keyBuf[0] = 0x16;
    this.mouseButtons = 0;
    this.lastMousePos = [0, 0];
    this._mousePt = [0, 0];
    this._canvasRect = null;
    this._canvasResizeObserver = null;
    this._stickRectUpdaters = [];
    this.pressedKeys = new Set();
    window.addEventListener('resize', () => {
      this._canvasRect = null;
      for (const refresh of this._stickRectUpdaters) refresh();
    });
    this.bindTouchControls();
    this.bindKeyboardMouse();
  }

  _observeCanvasRect() {
    if (this._canvasResizeObserver) {
      this._canvasResizeObserver.disconnect();
      this._canvasResizeObserver = null;
    }
    this._canvasRect = null;
    if (this.canvas && typeof ResizeObserver === 'function') {
      this._canvasResizeObserver = new ResizeObserver(() => {
        this._canvasRect = null;
      });
      this._canvasResizeObserver.observe(this.canvas);
    }
  }

  setCanvas(newCanvas) {
    this.canvas = newCanvas;
    this._observeCanvasRect();
    this.bindCanvasMouseEvents();
  }

  bindTouchControls() {
    const bindStick = (zoneId, nubId, axX, axY) => {
      const zone = document.getElementById(zoneId);
      const nub = document.getElementById(nubId);
      if (!zone || !nub) return;
      let pid = null;
      let zoneRect = null;
      const refreshRect = () => { zoneRect = zone.getBoundingClientRect(); };
      this._stickRectUpdaters.push(refreshRect);
      const update = (e) => {
        const r = zoneRect || (zoneRect = zone.getBoundingClientRect());
        const cx = r.left + r.width * 0.5, cy = r.top + r.height * 0.5;
        const maxR = r.width * 0.42;
        let dx = (e.clientX - cx) / maxR, dy = (e.clientY - cy) / maxR;
        const mag = Math.hypot(dx, dy);
        if (mag > 1) { dx /= mag; dy /= mag; }
        nub.style.transform = `translate(${(dx * maxR * 0.72).toFixed(1)}px,${(dy * maxR * 0.72).toFixed(1)}px)`;
        this.touchAxes[axX] = Math.round(dx * 32767);
        this.touchAxes[axY] = Math.round(-dy * 32767); // XInput +Y is up
      };
      zone.addEventListener('pointerdown', (e) => {
        e.preventDefault(); pid = e.pointerId; zone.setPointerCapture(pid); refreshRect(); update(e);
      });
      zone.addEventListener('pointermove', (e) => { if (e.pointerId === pid) { e.preventDefault(); update(e); } });
      const end = (e) => {
        if (e.pointerId !== pid) return;
        pid = null; nub.style.transform = 'translate(0,0)';
        this.touchAxes[axX] = 0; this.touchAxes[axY] = 0;
      };
      zone.addEventListener('pointerup', end);
      zone.addEventListener('pointercancel', end);
    };
    bindStick('stickL', 'nubL', 0, 1);
    bindStick('stickR', 'nubR', 2, 3);

    document.querySelectorAll('#touchPad .tp-btn').forEach((el) => {
      const bit = Number(el.dataset.bit || 0);
      const trig = el.dataset.trig || '';
      const down = (e) => {
        e.preventDefault();
        el.setPointerCapture(e.pointerId);
        el.classList.add('pressed');
        if (bit) this.touchBits |= bit;
        if (trig === 'lt') this.touchLT = 255;
        if (trig === 'rt') this.touchRT = 255;
        if (navigator.vibrate) try { navigator.vibrate(8); } catch (_) {}
      };
      const up = (e) => {
        e.preventDefault();
        el.classList.remove('pressed');
        if (bit) this.touchBits &= ~bit;
        if (trig === 'lt') this.touchLT = 0;
        if (trig === 'rt') this.touchRT = 0;
      };
      el.addEventListener('pointerdown', down);
      el.addEventListener('pointerup', up);
      el.addEventListener('pointercancel', up);
    });
  }

  bindKeyboardMouse() {
    const sendKey = (down, vk) => {
      const b = this._keyBuf;
      b[1] = down ? 1 : 0; b[2] = vk & 0xFF; b[3] = (vk >> 8) & 0xFF;
      this.sendBinary(b);
    };
    window.addEventListener('keydown', (e) => {
      if (!this.enabled || document.activeElement?.tagName === 'INPUT') return;
      if (e.code === 'F9') return;
      const vk = DOM_CODE_TO_VK[e.code];
      if (!vk) return;
      e.preventDefault();
      if (!this.pressedKeys.has(vk)) {
        this.pressedKeys.add(vk);
        sendKey(true, vk);
      }
    });
    window.addEventListener('keyup', (e) => {
      const vk = DOM_CODE_TO_VK[e.code];
      if (!vk || !this.pressedKeys.has(vk)) return;
      e.preventDefault();
      this.pressedKeys.delete(vk);
      sendKey(false, vk);
    });
    const sendMouse = (isRel, x, y, dx, dy, wheel, btns) => {
      const dv = this._mouseView;
      dv.setUint8(1, isRel ? 1 : 0);
      dv.setInt32(2, x | 0, true);
      dv.setInt32(6, y | 0, true);
      dv.setInt16(10, Math.max(-32767, Math.min(32767, dx | 0)), true);
      dv.setInt16(12, Math.max(-32767, Math.min(32767, dy | 0)), true);
      dv.setInt16(14, Math.max(-32767, Math.min(32767, wheel | 0)), true);
      dv.setUint8(16, btns & 0x1F);
      this.sendBinary(this._mouseBuf);
    };
    this._sendMouse = sendMouse;
    this.releaseAllInputs = () => {
      for (const vk of this.pressedKeys) sendKey(false, vk);
      this.pressedKeys.clear();
      if (this.mouseButtons !== 0) {
        this.mouseButtons = 0;
        const [lx, ly] = this.lastMousePos;
        sendMouse(false, lx, ly, 0, 0, 0, 0);
      }
      this.playRumble(0, 0, 0);
      document.querySelectorAll('#touchPad .tp-btn.pressed').forEach((el) => el.classList.remove('pressed'));
      const nubL = document.getElementById('nubL');
      const nubR = document.getElementById('nubR');
      if (nubL) nubL.style.transform = 'translate(0,0)';
      if (nubR) nubR.style.transform = 'translate(0,0)';
      if (this.touchBits || this.touchLT || this.touchRT || this.touchAxes.some((v) => v !== 0) || this.hasLastPad) {
        this.touchBits = 0;
        this.touchLT = 0;
        this.touchRT = 0;
        this.touchAxes.fill(0);
        this.hasLastPad = false;
        this.lastBits = 0;
        this.lastLT = 0;
        this.lastRT = 0;
        this.lastLX = 0;
        this.lastLY = 0;
        this.lastRX = 0;
        this.lastRY = 0;
        this._padBuf.fill(0, 1);
        this.sendBinary(this._padBuf);
      }
    };
    window.addEventListener('blur', () => this.releaseAllInputs());
    document.addEventListener('visibilitychange', () => { if (document.hidden) this.releaseAllInputs(); });

    const mapCoords = (e) => {
      const r = this._canvasRect || (this._canvasRect = this.canvas.getBoundingClientRect());
      const [vw, vh] = this.getVirtualSize();
      const sx = (e.clientX - r.left) / Math.max(1, r.width);
      const sy = (e.clientY - r.top) / Math.max(1, r.height);
      const uv = computeUvRect(vw, vh, Math.max(1, r.width), Math.max(1, r.height), this.getFitMode());
      const nx = Math.max(0, Math.min(1, uv[0] + sx * (uv[2] - uv[0])));
      const ny = Math.max(0, Math.min(1, uv[1] + sy * (uv[3] - uv[1])));
      const pt = this._mousePt;
      pt[0] = Math.round(nx * vw);
      pt[1] = Math.round(ny * vh);
      this.lastMousePos[0] = pt[0];
      this.lastMousePos[1] = pt[1];
      return pt;
    };
    const btnBit = (b) => b === 0 ? 1 : b === 2 ? 2 : b === 1 ? 4 : b === 3 ? 8 : b === 4 ? 16 : 0;
    this._mapCoords = mapCoords;
    this._btnBit = btnBit;

    window.addEventListener('mouseup', (e) => {
      const bit = btnBit(e.button);
      if (!(this.mouseButtons & bit)) return;
      this.mouseButtons &= ~bit;
      const isRel = document.pointerLockElement === this.canvas;
      const pt = mapCoords(e);
      sendMouse(isRel, pt[0], pt[1], 0, 0, 0, this.mouseButtons);
    });
    this._observeCanvasRect();
    this.bindCanvasMouseEvents();
  }

  bindCanvasMouseEvents() {
    const mapCoords = this._mapCoords;
    const sendMouse = this._sendMouse;
    const btnBit = this._btnBit;
    this.canvas.addEventListener('contextmenu', (e) => e.preventDefault());
    this.canvas.addEventListener('mousemove', (e) => {
      if (!this.enabled) return;
      const isRel = document.pointerLockElement === this.canvas;
      if (isRel) {
        sendMouse(true, this.lastMousePos[0], this.lastMousePos[1], e.movementX || 0, e.movementY || 0, 0, this.mouseButtons);
        return;
      }
      const pt = mapCoords(e);
      sendMouse(false, pt[0], pt[1], e.movementX || 0, e.movementY || 0, 0, this.mouseButtons);
    });
    this.canvas.addEventListener('mousedown', (e) => {
      if (!this.enabled) return;
      this.mouseButtons |= btnBit(e.button);
      const isRel = document.pointerLockElement === this.canvas;
      const pt = mapCoords(e);
      sendMouse(isRel, pt[0], pt[1], 0, 0, 0, this.mouseButtons);
    });
    this.canvas.addEventListener('wheel', (e) => {
      if (!this.enabled) return;
      e.preventDefault();
      const pt = mapCoords(e);
      const delta = e.deltaY < 0 ? 120 : e.deltaY > 0 ? -120 : 0;
      sendMouse(document.pointerLockElement === this.canvas, pt[0], pt[1], 0, 0, delta, this.mouseButtons);
    }, { passive: false });
  }

  pollGamepad(nowMs) {
    if (!this.enabled) return;
    let bits = this.touchBits;
    let lt = this.touchLT, rt = this.touchRT;
    let lx = this.touchAxes[0], ly = this.touchAxes[1], rx = this.touchAxes[2], ry = this.touchAxes[3];
    let active = (bits !== 0 || lt !== 0 || rt !== 0 || lx !== 0 || ly !== 0 || rx !== 0 || ry !== 0);

    if (navigator.getGamepads) {
      const pads = navigator.getGamepads();
      for (const gp of pads) {
        if (!gp || !gp.connected) continue;
        active = true;
        for (let i = 0; i < Math.min(gp.buttons.length, W3C_TO_XINPUT.length); i++) {
          if (gp.buttons[i]?.pressed && W3C_TO_XINPUT[i]) bits |= W3C_TO_XINPUT[i];
        }
        lt = Math.max(lt, Math.round((gp.buttons[6]?.value || 0) * 255));
        rt = Math.max(rt, Math.round((gp.buttons[7]?.value || 0) * 255));
        const dz = (v) => Math.abs(v) < 0.08 ? 0 : Math.max(-32767, Math.min(32767, Math.round(v * 32767)));
        const glx = dz(gp.axes[0] || 0), gly = dz(-(gp.axes[1] || 0));
        const grx = dz(gp.axes[2] || 0), gry = dz(-(gp.axes[3] || 0));
        if (Math.abs(glx) > Math.abs(lx)) lx = glx;
        if (Math.abs(gly) > Math.abs(ly)) ly = gly;
        if (Math.abs(grx) > Math.abs(rx)) rx = grx;
        if (Math.abs(gry) > Math.abs(ry)) ry = gry;
        break;
      }
    }
    if (!active && !this.hasLastPad) return;
    if (
      this.hasLastPad &&
      bits === this.lastBits &&
      lt === this.lastLT &&
      rt === this.lastRT &&
      lx === this.lastLX &&
      ly === this.lastLY &&
      rx === this.lastRX &&
      ry === this.lastRY &&
      nowMs - this.lastPadSent < 250
    ) return;
    if (active) {
      this.hasLastPad = true;
      this.lastBits = bits;
      this.lastLT = lt;
      this.lastRT = rt;
      this.lastLX = lx;
      this.lastLY = ly;
      this.lastRX = rx;
      this.lastRY = ry;
    } else {
      this.hasLastPad = false;
      this.lastBits = 0;
      this.lastLT = 0;
      this.lastRT = 0;
      this.lastLX = 0;
      this.lastLY = 0;
      this.lastRX = 0;
      this.lastRY = 0;
    }
    this.lastPadSent = nowMs;
    const dv = this._padView;
    dv.setUint32(1, bits >>> 0, true);
    dv.setUint8(5, lt); dv.setUint8(6, rt);
    dv.setInt16(7, lx, true); dv.setInt16(9, ly, true);
    dv.setInt16(11, rx, true); dv.setInt16(13, ry, true);
    this.sendBinary(this._padBuf);
  }

  playRumble(low, high, durationMs) {
    const isStop = (low === 0 && high === 0) || durationMs === 0;
    let played = false;
    if (navigator.getGamepads) {
      for (const gp of navigator.getGamepads()) {
        if (!gp?.connected || !gp.vibrationActuator) continue;
        if (isStop) {
          if (typeof gp.vibrationActuator.reset === 'function') {
            gp.vibrationActuator.reset().catch(() => {});
          } else if (gp.vibrationActuator.playEffect) {
            gp.vibrationActuator.playEffect('dual-rumble', {
              duration: 1, strongMagnitude: 0, weakMagnitude: 0,
            }).catch(() => {});
          }
          played = true;
        } else if (gp.vibrationActuator.playEffect) {
          gp.vibrationActuator.playEffect('dual-rumble', {
            duration: Math.min(1000, Math.max(20, durationMs)),
            strongMagnitude: low / 65535,
            weakMagnitude: high / 65535,
          }).catch(() => {});
          played = true;
        }
      }
    }
    if (!played && navigator.vibrate) {
      try {
        if (isStop) navigator.vibrate(0);
        else if (low > 4000 || high > 4000) navigator.vibrate(Math.min(200, Math.max(12, durationMs)));
      } catch (_) {}
    }
  }
}
