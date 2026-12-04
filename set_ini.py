import io

path = r"C:\Users\Martin\Downloads\jaxe-amd-v2026.12.03.1\jaxe.ini"
values = {
    "Quality": "Low",
    "Resolution": "540p",
    "Console": "Series S",
    "FrameRate": "Locked 60",
    "RayTracing": "Off",
    "Window": "Borderless",
    "Overlay": "Off",
    "Mouse": "On",
    "Performance": "Off",
    "Upscaler": "FSR 4",
    "UpscaleQuality": "Performance",
    "FrameGen": "Off",
    "Precompile": "On",
    "AntiLag": "On",
    "Ultrawide": "Off",
    "SkipIntro": "On",
    "WorldDetail": "Performance",
    "RenderScale": "Auto",
    "Efficiency": "Full speed",
    "Preset": "RX 7700 XT 12 GB (max fps)",
    "Memory": "32 GB RAM + 12 GB VRAM",
    "TextureMax": "2048",
    "TextureRoom": "85%",
    "CardBuffers": "2048",
    "UploadSpare": "1024",
    "PipelineWorkers": "Auto",
    "Logging": "Normal",
    "Extra": "",
}

with io.open(path, encoding="utf-8-sig") as f:
    lines = f.read().splitlines()

seen = set()
out = []
for line in lines:
    key = line.split("=", 1)[0]
    if key in values:
        out.append(f"{key}={values[key]}")
        seen.add(key)
    else:
        out.append(line)
for key, value in values.items():
    if key not in seen:
        out.append(f"{key}={value}")

with io.open(path, "w", encoding="utf-8-sig", newline="\r\n") as f:
    f.write("\n".join(out) + "\n")
print("ini updated")
