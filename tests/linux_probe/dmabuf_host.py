"""PeerParty DMA-BUF (`PPDB` v3) wire protocol helpers and mock Unix-socket host."""

from __future__ import annotations

import array
import os
import pathlib
import select
import socket
import struct
import threading
import time

# --- PeerParty DMA-BUF wire protocol (vk_proto/src/dmabuf.rs) ---

PPDB_MAGIC = b"PPDB"
PPDB_VERSION = 3
TAG_HELLO = 1
TAG_SURFACE = 2
TAG_FRAME = 3
TAG_RELEASE = 4
TAG_HOST_CAPS = 5
TAG_SURFACE_REJECT = 6
DRM_FORMAT_MOD_LINEAR = 0
VIRTUAL_SWAPCHAIN_HANDLE_BASE = 0x5050_5653_0000_0001


def _encode_ppdb_header(tag: int) -> bytes:
    return struct.pack("<4sIB3s", PPDB_MAGIC, PPDB_VERSION, tag, b"\x00\x00\x00")


def encode_host_caps_linear_only() -> bytes:
    payload = _encode_ppdb_header(TAG_HOST_CAPS) + bytes(16) + bytes(16) + struct.pack("<BB", 0, 0)
    return struct.pack("<I", len(payload)) + payload


def encode_release(generation: int, slot: int) -> bytes:
    payload = _encode_ppdb_header(TAG_RELEASE) + struct.pack("<IB", generation, slot)
    return struct.pack("<I", len(payload)) + payload


def encode_surface_reject(generation: int, *, force_linear: bool) -> bytes:
    payload = _encode_ppdb_header(TAG_SURFACE_REJECT) + struct.pack(
        "<IB", generation, 1 if force_linear else 0
    )
    return struct.pack("<I", len(payload)) + payload


class MockDmabufHost:
    """In-process Unix socket server speaking PeerParty's `PPDB` v3 DMA-BUF protocol."""

    def __init__(
        self,
        sock_path: pathlib.Path,
        *,
        reject_after_frames: tuple[int, int] | None = None,
    ) -> None:
        self.sock_path = sock_path
        # Optional (generation, frame_count_in_generation) after which to send SurfaceReject(force_linear=True).
        self.reject_after_frames = reject_after_frames
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(str(sock_path))
        self._srv.listen(4)
        self._srv.setblocking(False)

        self.hellos: list[dict[str, int]] = []
        self.surfaces: list[dict[str, int]] = []
        self.frames: list[dict[str, int | bool]] = []
        self.errors: list[str] = []
        self.rejected_generations: list[int] = []
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        self._thread.join(timeout=5.0)
        try:
            self._srv.close()
        except OSError:
            pass

    def _run(self) -> None:
        try:
            while True:
                timeout = 0.0 if self._stop.is_set() else 0.05
                rlist, _, _ = select.select([self._srv], [], [], timeout)
                if not rlist:
                    if self._stop.is_set():
                        break
                    continue
                try:
                    conn, _ = self._srv.accept()
                except OSError:
                    if self._stop.is_set():
                        break
                    continue
                with conn:
                    self._serve_conn(conn)
        except Exception as exc:
            self.errors.append(f"mock host exception: {exc}")

    def _send_all(self, conn: socket.socket, data: bytes) -> bool:
        view = memoryview(data)
        sent = 0
        deadline = time.monotonic() + 2.0
        while sent < len(data):
            try:
                n = conn.send(view[sent:])
                if n == 0:
                    return False
                sent += n
            except BlockingIOError:
                rem = deadline - time.monotonic()
                if rem <= 0:
                    self.errors.append("mock host send timed out")
                    return False
                _, wlist, _ = select.select([], [conn], [], rem)
                if not wlist:
                    continue
            except (BrokenPipeError, ConnectionResetError):
                return False
        return True

    def _serve_conn(self, conn: socket.socket) -> None:
        conn.setblocking(False)
        buf = bytearray()
        fds: list[int] = []
        gen_frame_counts: dict[int, int] = {}
        try:
            while True:
                timeout = 0.0 if self._stop.is_set() else 0.05
                rlist, _, _ = select.select([conn], [], [], timeout)
                if not rlist:
                    if self._stop.is_set():
                        break
                    continue
                try:
                    data, ancdata, msg_flags, _ = conn.recvmsg(
                        4096, socket.CMSG_SPACE(16 * array.array("i").itemsize)
                    )
                except BlockingIOError:
                    if self._stop.is_set():
                        break
                    continue
                except (ConnectionResetError, BrokenPipeError):
                    break
                except OSError as exc:
                    self.errors.append(f"recvmsg error: {exc}")
                    break
                for cmsg_level, cmsg_type, cmsg_data in ancdata:
                    if cmsg_level == socket.SOL_SOCKET and cmsg_type == socket.SCM_RIGHTS:
                        arr = array.array("i")
                        arr.frombytes(cmsg_data[: len(cmsg_data) - (len(cmsg_data) % arr.itemsize)])
                        fds.extend(arr)
                if msg_flags & socket.MSG_CTRUNC:
                    self.errors.append("recvmsg ancillary data truncated (MSG_CTRUNC)")
                    break
                if not data:
                    break
                buf.extend(data)

                while len(buf) >= 4:
                    msg_len = struct.unpack_from("<I", buf, 0)[0]
                    if msg_len == 0 or msg_len > 65536:
                        self.errors.append(f"invalid PPDB frame length: {msg_len}")
                        return
                    if len(buf) < 4 + msg_len:
                        break
                    payload = bytes(buf[4 : 4 + msg_len])
                    del buf[: 4 + msg_len]
                    self._handle_payload(conn, payload, fds, gen_frame_counts)
        finally:
            for fd in fds:
                try:
                    os.close(fd)
                except OSError:
                    pass

    def _pop_fds(self, fds: list[int], count: int, label: str) -> list[int]:
        if len(fds) < count:
            self.errors.append(f"{label}: expected {count} SCM_RIGHTS fd(s), got {len(fds)}")
            got = list(fds)
            fds.clear()
            return got
        got = fds[:count]
        del fds[:count]
        return got

    def _handle_payload(
        self,
        conn: socket.socket,
        payload: bytes,
        fds: list[int],
        gen_frame_counts: dict[int, int],
    ) -> None:
        if len(payload) < 12:
            self.errors.append(f"truncated PPDB header ({len(payload)} bytes)")
            return
        magic, version, tag, pad = struct.unpack_from("<4sIB3s", payload, 0)
        if magic != PPDB_MAGIC or version != PPDB_VERSION or pad != b"\x00\x00\x00":
            self.errors.append(
                f"invalid PPDB header: magic={magic!r} version={version} pad={pad!r}"
            )
            return

        if tag == TAG_HELLO:
            if len(payload) != 20:
                self.errors.append(f"unexpected Hello length: {len(payload)}")
                return
            pid, slot = struct.unpack_from("<II", payload, 12)
            self.hellos.append({"pid": pid, "slot": slot})
            self._send_all(conn, encode_host_caps_linear_only())
        elif tag == TAG_SURFACE:
            if len(payload) != 79:
                self.errors.append(f"unexpected Surface length: {len(payload)}")
                return
            gen, w, h, vk_fmt, dxgi_fmt, cs, modifier, plane_cnt, slot_cnt = struct.unpack_from(
                "<IIIIIIQBB", payload, 12
            )
            planes = []
            off = 12 + struct.calcsize("<IIIIIIQBB")
            for _ in range(4):
                p_off, p_stride = struct.unpack_from("<II", payload, off)
                planes.append((p_off, p_stride))
                off += 8
            y_flip = payload[off]
            surf_fds = self._pop_fds(fds, slot_cnt, f"Surface(gen={gen})")
            for fd in surf_fds:
                try:
                    os.close(fd)
                except OSError:
                    pass
            if gen == 0 or w == 0 or h == 0 or slot_cnt == 0 or plane_cnt == 0:
                self.errors.append(
                    f"invalid Surface fields: gen={gen} {w}x{h} slots={slot_cnt} planes={plane_cnt}"
                )
            elif any(planes[i][1] == 0 for i in range(min(plane_cnt, 4))):
                self.errors.append(f"Surface(gen={gen}) has zero plane stride: {planes}")
            self.surfaces.append(
                {
                    "generation": gen,
                    "width": w,
                    "height": h,
                    "vk_format": vk_fmt,
                    "dxgi_format": dxgi_fmt,
                    "color_space": cs,
                    "drm_modifier": modifier,
                    "plane_count": plane_cnt,
                    "slot_count": slot_cnt,
                    "y_flip": y_flip,
                    "fd_count": len(surf_fds),
                }
            )
        elif tag == TAG_FRAME:
            if len(payload) != 22:
                self.errors.append(f"unexpected Frame length: {len(payload)}")
                return
            gen, slot, has_sync_fd, seq = struct.unpack_from("<IBBI", payload, 12)
            frame_fds = self._pop_fds(fds, 1 if has_sync_fd else 0, f"Frame(gen={gen}, seq={seq})")
            for fd in frame_fds:
                try:
                    os.close(fd)
                except OSError:
                    pass
            self.frames.append(
                {
                    "generation": gen,
                    "slot": slot,
                    "has_sync_fd": bool(has_sync_fd),
                    "seq": seq,
                }
            )
            if not self._send_all(conn, encode_release(gen, slot)):
                return
            gen_frame_counts[gen] = gen_frame_counts.get(gen, 0) + 1
            if (
                self.reject_after_frames is not None
                and gen == self.reject_after_frames[0]
                and gen_frame_counts[gen] == self.reject_after_frames[1]
                and gen not in self.rejected_generations
            ):
                self.rejected_generations.append(gen)
                self._send_all(conn, encode_surface_reject(gen, force_linear=True))
        else:
            self.errors.append(f"unexpected PPDB tag from layer: {tag}")
