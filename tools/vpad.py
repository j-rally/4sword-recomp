"""Virtual Xbox 360 controller through the ViGEmBus driver (no client library needed).

Usage: python tools/vpad.py SECONDS "t:buttons,t:buttons,..." [logfile]
  t is seconds since start; buttons is '+'-joined: a b x y lb rb back start up down left right
  lt rt (full triggers), lx-/lx+/ly-/ly+ (left stick to the edge), or empty (release all).
Rumble notifications from the bus (what the game -> app -> gilrs asked for) are printed
with timestamps. Used for end-to-end controller + rumble tests of the window build.
"""
import ctypes as C
import ctypes.wintypes as W
import sys, threading, time

k32 = C.WinDLL("kernel32", use_last_error=True)
sapi = C.WinDLL("setupapi", use_last_error=True)


class GUID(C.Structure):
    _fields_ = [("d1", C.c_uint32), ("d2", C.c_uint16), ("d3", C.c_uint16), ("d4", C.c_ubyte * 8)]


BUS_GUID = GUID(0x96E42B22, 0xF5E9, 0x42F8, (C.c_ubyte * 8)(0xB0, 0x43, 0xED, 0x0F, 0x93, 0x2F, 0x01, 0x4F))


class SP_DEVICE_INTERFACE_DATA(C.Structure):
    _fields_ = [("cbSize", W.DWORD), ("guid", GUID), ("flags", W.DWORD), ("reserved", C.c_size_t)]


class OVERLAPPED(C.Structure):
    _fields_ = [("Internal", C.c_size_t), ("InternalHigh", C.c_size_t), ("Offset", W.DWORD), ("OffsetHigh", W.DWORD), ("hEvent", W.HANDLE)]


sapi.SetupDiGetClassDevsW.restype = W.HANDLE
sapi.SetupDiGetClassDevsW.argtypes = [C.POINTER(GUID), W.LPCWSTR, W.HWND, W.DWORD]
sapi.SetupDiEnumDeviceInterfaces.argtypes = [W.HANDLE, C.c_void_p, C.POINTER(GUID), W.DWORD, C.POINTER(SP_DEVICE_INTERFACE_DATA)]
sapi.SetupDiGetDeviceInterfaceDetailW.argtypes = [W.HANDLE, C.POINTER(SP_DEVICE_INTERFACE_DATA), C.c_void_p, W.DWORD, C.POINTER(W.DWORD), C.c_void_p]
k32.CreateFileW.restype = W.HANDLE
k32.CreateFileW.argtypes = [W.LPCWSTR, W.DWORD, W.DWORD, C.c_void_p, W.DWORD, W.DWORD, W.HANDLE]
k32.DeviceIoControl.argtypes = [W.HANDLE, W.DWORD, C.c_void_p, W.DWORD, C.c_void_p, W.DWORD, C.POINTER(W.DWORD), C.POINTER(OVERLAPPED)]
k32.GetOverlappedResult.argtypes = [W.HANDLE, C.POINTER(OVERLAPPED), C.POINTER(W.DWORD), W.BOOL]
k32.CreateEventW.restype = W.HANDLE


def ctl(index, access):  # CTL_CODE(FILE_DEVICE_BUS_EXTENDER, index, METHOD_BUFFERED, access)
    return (0x2A << 16) | (access << 14) | (index << 2)


BASE = 0x801
IOCTL_PLUGIN = ctl(BASE + 0x000, 2)
IOCTL_UNPLUG = ctl(BASE + 0x001, 2)
IOCTL_CHECK_VERSION = ctl(BASE + 0x002, 2)
IOCTL_WAIT_READY = ctl(BASE + 0x003, 2)
IOCTL_XUSB_NOTIFY = ctl(BASE + 0x200, 3)
IOCTL_XUSB_REPORT = ctl(BASE + 0x201, 2)


def open_bus():
    h = sapi.SetupDiGetClassDevsW(C.byref(BUS_GUID), None, None, 0x12)  # PRESENT | DEVICEINTERFACE
    d = SP_DEVICE_INTERFACE_DATA()
    d.cbSize = C.sizeof(d)
    if not sapi.SetupDiEnumDeviceInterfaces(h, None, C.byref(BUS_GUID), 0, C.byref(d)):
        raise SystemExit("ViGEmBus not found")
    need = W.DWORD()
    sapi.SetupDiGetDeviceInterfaceDetailW(h, C.byref(d), None, 0, C.byref(need), None)
    buf = C.create_string_buffer(need.value)
    C.cast(buf, C.POINTER(W.DWORD))[0] = 8  # cbSize of SP_DEVICE_INTERFACE_DETAIL_DATA_W on x64
    if not sapi.SetupDiGetDeviceInterfaceDetailW(h, C.byref(d), buf, need, None, None):
        raise SystemExit(f"detail failed {C.get_last_error()}")
    path = C.wstring_at(C.addressof(buf) + 4)
    f = k32.CreateFileW(path, 0xC0000000, 3, None, 3, 0x40000080, None)  # RW, share RW, OPEN_EXISTING, OVERLAPPED
    if f == W.HANDLE(-1).value:
        raise SystemExit(f"open failed {C.get_last_error()}")
    return f


def ioctl(f, code, inb, outb=None, wait=True):
    ov = OVERLAPPED()
    ov.hEvent = k32.CreateEventW(None, True, False, None)
    n = W.DWORD()
    ob = outb if outb is not None else None
    ok = k32.DeviceIoControl(f, code, inb, len(inb), ob, len(ob) if ob is not None else 0, C.byref(n), C.byref(ov))
    if not ok and C.get_last_error() != 997:  # ERROR_IO_PENDING
        return False
    if wait:
        r = k32.GetOverlappedResult(f, C.byref(ov), C.byref(n), True)
        k32.CloseHandle(ov.hEvent)
        return bool(r)
    return ov


def u32(*v):
    import struct
    return struct.pack("<" + "I" * len(v), *v)


BTN = {"up": 0x1, "down": 0x2, "left": 0x4, "right": 0x8, "start": 0x10, "back": 0x20, "lb": 0x100, "rb": 0x200,
       "a": 0x1000, "b": 0x2000, "x": 0x4000, "y": 0x8000}


def report(serial, spec):
    import struct
    btn, lt, rt, lx, ly = 0, 0, 0, 0, 0
    for k in filter(None, spec.split("+")):
        if k in BTN:
            btn |= BTN[k]
        elif k == "lt":
            lt = 255
        elif k == "rt":
            rt = 255
        elif k == "lx-":
            lx = -32768
        elif k == "lx+":
            lx = 32767
        elif k == "ly-":
            ly = -32768
        elif k == "ly+":
            ly = 32767
    return struct.pack("<IIHBBhhhh", 20, serial, btn, lt, rt, lx, ly, 0, 0)


def main():
    secs = float(sys.argv[1])
    sched = []
    for item in filter(None, sys.argv[2].split(",")) if len(sys.argv) > 2 else []:
        t, _, b = item.partition(":")
        sched.append((float(t), b))
    log = open(sys.argv[3], "w") if len(sys.argv) > 3 else sys.stdout
    f = open_bus()
    if not ioctl(f, IOCTL_CHECK_VERSION, u32(8, 0x0001)):
        raise SystemExit(f"version check failed {C.get_last_error()}")
    serial = 1
    while not ioctl(f, IOCTL_PLUGIN, u32(16, serial, 0) + bytes([0x5E, 0x04, 0x8E, 0x02])):  # X360 045E:028E
        serial += 1
        if serial > 16:
            raise SystemExit(f"plugin failed {C.get_last_error()}")
    ioctl(f, IOCTL_WAIT_READY, u32(8, serial))
    print(f"virtual Xbox 360 pad plugged in (serial {serial})", file=log, flush=True)
    t0 = time.time()
    stop = False

    def notify():
        last = None
        while not stop:
            out = C.create_string_buffer(12)
            inb = u32(12, serial) + bytes(4)
            if not ioctl(f, IOCTL_XUSB_NOTIFY, inb, out):
                time.sleep(0.05)
                continue
            large, small, led = out.raw[8], out.raw[9], out.raw[10]
            if True:
                last = (large, small)
                print(f"{time.time() - t0:8.3f} rumble large={large} small={small} led={led}", file=log, flush=True)

    threading.Thread(target=notify, daemon=True).start()
    k = 0
    cur = ""
    while time.time() - t0 < secs:
        now = time.time() - t0
        while k < len(sched) and sched[k][0] <= now:
            cur = sched[k][1]
            k += 1
            print(f"{now:8.3f} pad {cur or '-'}", file=log, flush=True)
        ioctl(f, IOCTL_XUSB_REPORT, report(serial, cur))
        time.sleep(0.008)
    stop = True
    ioctl(f, IOCTL_UNPLUG, u32(8, serial))
    print("unplugged", file=log, flush=True)


if __name__ == "__main__":
    main()
