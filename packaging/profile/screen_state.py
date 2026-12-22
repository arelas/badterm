"""Whether a Mac's screen is showing anything: asleep, locked, and its rate. Reads only."""
import ctypes
import ctypes.util
import subprocess

cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
cg.CGMainDisplayID.restype = ctypes.c_uint32
cg.CGDisplayCopyDisplayMode.restype = ctypes.c_void_p
cg.CGDisplayModeGetRefreshRate.restype = ctypes.c_double
cg.CGDisplayModeGetRefreshRate.argtypes = [ctypes.c_void_p]
d = cg.CGMainDisplayID()
mode = cg.CGDisplayCopyDisplayMode(d)
rate = cg.CGDisplayModeGetRefreshRate(mode) if mode else 0
root = subprocess.run(["ioreg", "-n", "Root", "-d1", "-w0"], capture_output=True, text=True).stdout
locked = '"CGSSessionScreenIsLocked"=Yes' in root
console = '"kCGSSessionOnConsoleKey"=Yes' in root
print(
    f"screen: asleep {bool(cg.CGDisplayIsAsleep(d))}, active {bool(cg.CGDisplayIsActive(d))}, "
    f"mode {rate:.0f} Hz, session locked {locked}, on the console {console}"
)
