"""Replace everything from '# ---------- window ----------' in the installed
launcher with newui.ps1 (the maintained copy of that section)."""
import io

launcher = r"C:\Users\Martin\Downloads\jaxe-amd-v2026.12.03.1\jaxe.ps1"
section = r"C:\Users\Martin\Desktop\jaxe-src\newui.ps1"
marker = "# ---------- window ----------"

with io.open(launcher, encoding="utf-8-sig") as f:
    text = f.read()
with io.open(section, encoding="utf-8-sig") as f:
    ui = f.read()

cut = text.index(marker)
out = text[:cut] + ui

with io.open(launcher, "w", encoding="utf-8-sig", newline="\r\n") as f:
    f.write(out)
print("spliced:", len(out), "chars")
