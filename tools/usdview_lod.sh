#!/bin/zsh
# usdview with the Duerer live-LOD plugin (menu "Dürer LOD") and, when available, the Cycles Hydra
# render delegate (renderer menu / --renderer Cycles).
#
#   tools/usdview_lod.sh <export>/stage/world.usda [usdview options]
#
# Opens the stage unloaded (--unloaded) and starts Live LOD: chunks around the camera are loaded,
# the rest of a LOD export shows the merged overview. DUERER_STREAM=0 = old behaviour (load all).
#
# Cycles needs an OpenUSD built with oneTBB (~/USD-onetbb): its precompiled libraries use oneTBB
# 2022, while ~/USD is built with TBB 2020 and both cannot be loaded into one process.
# Override the USD install with DUERER_USD=/path/to/usd.
HERE=${0:A:h}
USD_ROOT=${DUERER_USD:-}
if [[ -z "$USD_ROOT" ]]; then
  if [[ -x "$HOME/USD-onetbb/bin/usdview" ]]; then USD_ROOT="$HOME/USD-onetbb"; else USD_ROOT="$HOME/USD"; fi
fi
PYLIB=$(ls -d "$USD_ROOT"/lib/python*/site-packages "$USD_ROOT"/lib/python 2>/dev/null | head -1)
export PYTHONPATH="$HERE/usdview_lod:$PYLIB"
PLUG="$HERE/usdview_lod"
if [[ "$USD_ROOT" == "$HOME/USD-onetbb" && -f "$HOME/cycles-src/install-onetbb/hydra/plugInfo.json" ]]; then
  PLUG="$PLUG:$HOME/cycles-src/install-onetbb/hydra"
fi
export PXR_PLUGINPATH_NAME="$PLUG"
# Cycles picks its device once, when the renderer starts; without this it renders on the CPU.
export CYCLES_DEVICE="${CYCLES_DEVICE:-METAL}"
# Cycles needs an OCIO config that knows "sRGB" (else: "Colorspace sRGB not found" and wrong texture colours)
if [[ -z "${OCIO:-}" ]]; then
  for c in /Applications/Blender*.app/Contents/Resources/*/datafiles/colormanagement/config.ocio(N); do export OCIO="$c"; break; done
fi
echo "usdview from $USD_ROOT, plugins: $PLUG, Cycles device: $CYCLES_DEVICE, OCIO: ${OCIO:-none}" >&2
# With Cycles available, open world_cycles.usda (native Cycles materials) instead of world.usda.
ARGS=("$@")
if [[ "$PXR_PLUGINPATH_NAME" == *cycles* ]]; then
  for i in {1..${#ARGS}}; do
    if [[ "${ARGS[$i]}" == *world.usda && -f "${ARGS[$i]:h}/world_cycles.usda" ]]; then
      ARGS[$i]="${ARGS[$i]:h}/world_cycles.usda"
      echo "opening ${ARGS[$i]} (Cycles materials layered over world.usda)" >&2
    fi
  done
fi
# Streaming exports (v0.1.12 LOD): open without loading chunk payloads (the overview is always
# loaded) and let the plugin load the chunks around the camera. DUERER_STREAM=0 loads everything.
EXTRA=()
# Start in Storm (interactive); Cycles is in the Hydra renderer menu. Pass --renderer to override.
if [[ " ${ARGS[*]} " != *" --renderer "* && " ${ARGS[*]} " != *" -r "* ]]; then
  EXTRA+=(--renderer Storm)
fi
if [[ "${DUERER_STREAM:-1}" == "1" ]]; then
  EXTRA+=(--unloaded)
  export DUERER_LIVE_LOD=1
fi
exec "$USD_ROOT/bin/usdview" "${EXTRA[@]}" "${ARGS[@]}"
