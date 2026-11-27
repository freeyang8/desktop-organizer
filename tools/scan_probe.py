"""
桌面扫描基线探测（Phase 1 验收基准用）

目的：在写任何扫描代码之前，先用 Windows 原生 API 拿到桌面目录的真实条目与属性，
确定「原始条目 / 过滤条目 / 可展示条目 / .lnk 数量」四个口径，避免验收基准不一致。

只读操作，不修改任何文件。
"""

import os
import ctypes
from ctypes import wintypes

GetFileAttributesW = ctypes.windll.kernel32.GetFileAttributesW
GetFileAttributesW.argtypes = [wintypes.LPCWSTR]
GetFileAttributesW.restype = wintypes.DWORD

INVALID = 0xFFFFFFFF
FILE_ATTRIBUTE_HIDDEN = 0x00000002
FILE_ATTRIBUTE_SYSTEM = 0x00000004


def get_attrs(path: str):
    a = GetFileAttributesW(path)
    return None if a == INVALID else a


def probe(tag: str, directory: str):
    total = 0
    folders = 0
    hidden = 0
    system = 0
    desktop_ini = 0
    filtered = 0
    shown = 0
    lnk_names = []
    filtered_names = []

    for entry in os.scandir(directory):
        total += 1
        attrs = get_attrs(entry.path) or 0
        is_hidden = bool(attrs & FILE_ATTRIBUTE_HIDDEN)
        is_system = bool(attrs & FILE_ATTRIBUTE_SYSTEM)
        is_dir = entry.is_dir()
        name_lower = entry.name.lower()

        if is_dir:
            folders += 1
        if is_hidden:
            hidden += 1
        if is_system:
            system += 1
        if name_lower == "desktop.ini":
            desktop_ini += 1
        if name_lower.endswith(".lnk"):
            lnk_names.append(entry.name)

        drop = is_hidden or is_system or name_lower == "desktop.ini"
        if drop:
            filtered += 1
            filtered_names.append(entry.name)
        else:
            shown += 1

    return {
        "tag": tag,
        "path": directory,
        "total": total,
        "folders": folders,
        "files": total - folders,
        "hidden": hidden,
        "system": system,
        "desktop_ini": desktop_ini,
        "filtered": filtered,
        "shown": shown,
        "lnk": len(lnk_names),
        "lnk_names": lnk_names,
        "filtered_names": filtered_names,
    }


TARGETS = [
    ("user", os.path.join(os.path.expanduser("~"), "Desktop")),
    ("public", r"C:\Users\Public\Desktop"),
]

results = [probe(t, d) for t, d in TARGETS]

for r in results:
    print(f"[{r['tag']}] {r['path']}")
    print(f"  原始条目      : {r['total']}  (文件 {r['files']} / 文件夹 {r['folders']})")
    print(f"  隐藏属性      : {r['hidden']}")
    print(f"  系统属性      : {r['system']}")
    print(f"  desktop.ini   : {r['desktop_ini']}")
    print(f"  被过滤        : {r['filtered']}  {r['filtered_names']}")
    print(f"  可展示        : {r['shown']}")
    print(f"  .lnk 快捷方式 : {r['lnk']}")
    for n in r["lnk_names"]:
        print(f"      - {n}")
    print()

sum_total = sum(r["total"] for r in results)
sum_filtered = sum(r["filtered"] for r in results)
sum_shown = sum(r["shown"] for r in results)
sum_lnk = sum(r["lnk"] for r in results)
sum_folders = sum(r["folders"] for r in results)

print("=" * 52)
print(f"原始扫描条目      : {sum_total}")
print(f"被过滤条目        : {sum_filtered}")
print(f"过滤后可展示条目  : {sum_shown}")
print(f"其中文件夹        : {sum_folders}")
print(f"其中 .lnk 快捷方式: {sum_lnk}")
print("=" * 52)

