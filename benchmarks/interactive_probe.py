#!/usr/bin/env python3
"""Probe time-to-interactive by typing harmless characters and detecting screen changes."""
import argparse, ctypes, json, os, pathlib, subprocess, sys, time
from ctypes import wintypes
from PIL import ImageGrab, ImageChops

user32 = ctypes.windll.user32
user32.SetProcessDPIAware()
LRESULT = ctypes.c_ssize_t
WNDENUMPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

class RECT(ctypes.Structure):
    _fields_ = [("left", ctypes.c_long), ("top", ctypes.c_long), ("right", ctypes.c_long), ("bottom", ctypes.c_long)]

def windows_for_pid(pid):
    out = []
    def cb(hwnd, _):
        wp = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(wp))
        if wp.value == pid and user32.IsWindowVisible(hwnd):
            out.append(hwnd)
        return True
    user32.EnumWindows(WNDENUMPROC(cb), 0)
    return out

def window_area(hwnd):
    r = RECT(); user32.GetWindowRect(hwnd, ctypes.byref(r))
    return max(0, r.right - r.left) * max(0, r.bottom - r.top)

def focus_window(hwnd):
    user32.ShowWindow(hwnd, 3)
    user32.BringWindowToTop(hwnd)
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.04)
    r = RECT(); user32.GetWindowRect(hwnd, ctypes.byref(r))
    x = r.left + (r.right - r.left) * 2 // 3
    y = r.top + (r.bottom - r.top) // 2
    user32.SetCursorPos(x, y)
    user32.mouse_event(0x0002, 0, 0, 0, 0)
    user32.mouse_event(0x0004, 0, 0, 0, 0)
    time.sleep(0.06)
    return r

def capture(rect, size=(240, 136)):
    img = ImageGrab.grab(bbox=(rect.left, rect.top, rect.right, rect.bottom))
    return img.convert("RGB").resize(size)

def key_tap(vk):
    user32.keybd_event(vk, 0, 0, 0)
    user32.keybd_event(vk, 0, 2, 0)

def diff_count(a, b, threshold=24):
    d = ImageChops.difference(a, b)
    n = 0
    for px in d.get_flattened_data():
        if max(px) >= threshold:
            n += 1
    return n

def kill_tree(pid):
    subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

def one_sample(exe, args, cwd, env, timeout):
    start = time.perf_counter()
    p = subprocess.Popen([exe] + args, cwd=cwd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    hwnd = None
    while time.perf_counter() - start < timeout:
        wins = [w for w in windows_for_pid(p.pid) if window_area(w) > 300000]
        if wins:
            hwnd = max(wins, key=window_area)
            break
        if p.poll() is not None:
            raise RuntimeError("process exited before window")
        time.sleep(0.005)
    if hwnd is None:
        kill_tree(p.pid); raise RuntimeError("window timeout")
    window_ms = (time.perf_counter() - start) * 1000
    rect = focus_window(hwnd)
    interactive_ms = None
    changed_pixels = 0
    while time.perf_counter() - start < timeout:
        before = capture(rect)
        # Send several visible characters to make the change detectable after downscaling.
        for _ in range(6):
            key_tap(0x58)  # X
        time.sleep(0.035)
        after = capture(rect)
        changed_pixels = diff_count(before, after)
        if 8 <= changed_pixels <= 1000:
            interactive_ms = (time.perf_counter() - start) * 1000
            break
        time.sleep(0.02)
    kill_tree(p.pid)
    try: p.wait(timeout=2)
    except subprocess.TimeoutExpired: pass
    return window_ms, interactive_ms, changed_pixels

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--name", required=True)
    ap.add_argument("--exe", required=True)
    ap.add_argument("--arg", action="append", default=[])
    ap.add_argument("--cwd", required=True)
    ap.add_argument("--samples", type=int, default=3)
    ap.add_argument("--warmup", type=int, default=1)
    ap.add_argument("--timeout", type=float, default=15)
    ap.add_argument("--output", default="")
    ns = ap.parse_args()
    results = []
    rows = []
    for i in range(ns.warmup + ns.samples):
        try:
            w, it, changes = one_sample(ns.exe, ns.arg, ns.cwd, os.environ.copy(), ns.timeout)
            status = "ok" if it is not None else "timeout"
        except Exception as e:
            w, it, changes, status = None, None, 0, f"error:{e}"
        tag = "Warmup" if i < ns.warmup else "Sample"
        print(f"{tag} {i+1}: status={status} window={w and round(w,2)} interactive={it and round(it,2)} ms changes={changes}", flush=True)
        if i >= ns.warmup:
            results.append((w, it))
            rows.append({"sample": len(rows)+1, "status": status, "window_ms": None if w is None else round(w,2), "interactive_ms": None if it is None else round(it,2), "changed_pixels": changes})
        time.sleep(0.25)
    good = [(w, it) for w, it in results if w is not None and it is not None]
    if good:
        ws = sorted(x[0] for x in good); its = sorted(x[1] for x in good)
        def pct(a, q): return a[min(len(a)-1, int(round((len(a)-1)*q)))]
        summary = {"name": ns.name, "successful_samples": len(good), "total_samples": ns.samples, "median_window_ms": round(pct(ws,0.5),2), "p95_window_ms": round(pct(ws,0.95),2), "median_interactive_ms": round(pct(its,0.5),2), "p95_interactive_ms": round(pct(its,0.95),2), "changed_pixels_limit": 1000}
        print(f"SUMMARY {ns.name}: n={len(good)} median_window={summary['median_window_ms']:.2f} p95_window={summary['p95_window_ms']:.2f} median_interactive={summary['median_interactive_ms']:.2f} p95_interactive={summary['p95_interactive_ms']:.2f} ms")
        if ns.output:
            out = pathlib.Path(ns.output); out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(json.dumps({"summary": summary, "samples": rows, "host": os.environ.get("COMPUTERNAME", "unknown"), "method": "after main window appears, focus editor region and type six X characters; accept when 8..1000 downsampled pixels change between consecutive captures (excludes full-workbench repaint deltas)"}, indent=2) + "\n", encoding="utf-8")

if __name__ == "__main__":
    main()
