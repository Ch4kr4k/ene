#!/usr/bin/env bash
# build-vscode-extension.sh — Pack editors/vscode as a .vsix, and install it.
#
# Usage:
#   scripts/build-vscode-extension.sh                  # writes editors/vscode/ene.vsix
#   scripts/build-vscode-extension.sh --install code   # and installs it in that editor
#                                                      # (code, codium, rscode, …)
#
# The extension is plain JavaScript: a .vsix is a zip of it with a manifest.
set -euo pipefail

editor=""
case "${1:-}" in
    "") ;;
    --install) editor="${2:?--install needs an editor command, e.g. code}" ;;
    --help|-h) sed -n '2,9p' "$0" | sed 's/^# //; s/^#//'; exit 0 ;;
    *) echo "error: unknown argument: $1" >&2; exit 2 ;;
esac

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../editors/vscode" && pwd)"
python3 - "$DIR" <<'PY'
import json, sys, zipfile
from pathlib import Path
from xml.sax.saxutils import escape, quoteattr

root = Path(sys.argv[1])
package = json.loads((root / "package.json").read_text())
kind = ",".join(package["extensionKind"])
manifest = f"""<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011">
  <Metadata>
    <Identity Language="en-US" Id={quoteattr(package["name"])} Version={quoteattr(package["version"])} Publisher={quoteattr(package["publisher"])}/>
    <DisplayName>{escape(package["displayName"])}</DisplayName>
    <Description xml:space="preserve">{escape(package["description"])}</Description>
    <Categories>{escape(",".join(package["categories"]))}</Categories>
    <Properties>
      <Property Id="Microsoft.VisualStudio.Code.Engine" Value={quoteattr(package["engines"]["vscode"])}/>
      <Property Id="Microsoft.VisualStudio.Code.ExtensionKind" Value={quoteattr(kind)}/>
    </Properties>
  </Metadata>
  <Installation><InstallationTarget Id="Microsoft.VisualStudio.Code"/></Installation>
  <Dependencies/>
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true"/>
    <Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/README.md" Addressable="true"/>
  </Assets>
</PackageManifest>
"""
types = """<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension=".json" ContentType="application/json"/><Default Extension=".vsixmanifest" ContentType="text/xml"/><Default Extension=".js" ContentType="application/javascript"/><Default Extension=".css" ContentType="text/css"/><Default Extension=".svg" ContentType="image/svg+xml"/><Default Extension=".md" ContentType="text/markdown"/></Types>
"""
files = ["package.json", "README.md", "extension.js", "server.js"]
files += sorted(str(path.relative_to(root)) for path in (root / "media").iterdir())
with zipfile.ZipFile(root / "ene.vsix", "w", zipfile.ZIP_DEFLATED) as archive:
    archive.writestr("extension.vsixmanifest", manifest)
    archive.writestr("[Content_Types].xml", types)
    for name in files:
        archive.write(root / name, f"extension/{name}")
PY
echo "✓ Packed $DIR/ene.vsix" >&2
if [[ -n "$editor" ]]; then
    "$editor" --install-extension "$DIR/ene.vsix" --force
fi
