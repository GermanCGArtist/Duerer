#!/bin/zsh
# Run one test export into export/<version>_<YYYYMMDD-HHMM>_<desc>/ with run.log + verification.
#
# usage: tools/run_test.sh <desc> [--render] [--no-verify] [--expect x1,z1,x2,z2] -- <duerer export args (without --out)>
# --no-verify: skip verify_usd.py (it traverses every chunk: hours for 65k-chunk exports)
set -euo pipefail
HERE=${0:A:h}
VER_DIR=${HERE:h}
ROOT=${VER_DIR:h:h}
VERSION=${VER_DIR:t}
BIN=$VER_DIR/bin/duerer
PY=$ROOT/.venv-usd/bin/python
BLENDER="/Applications/Blender 5.app/Contents/MacOS/Blender"

DESC=$1; shift
RENDER=0; EXPECT=""; VERIFY=1
while [[ $# -gt 0 && $1 != "--" ]]; do
  case $1 in
    --render) RENDER=1 ;;
    --expect) EXPECT=$2; shift ;;
    --no-verify) VERIFY=0 ;;
  esac
  shift
done
[[ ${1:-} == "--" ]] && shift

# DUERER_EXPORT_ROOT: write the run folder elsewhere (e.g. an external disk); default <project>/export
RUN=${DUERER_EXPORT_ROOT:-$ROOT/export}/${VERSION}_$(date +%Y%m%d-%H%M)_${DESC}
mkdir -p $RUN
LOG=$RUN/run.log
{
  echo "# Duerer test run $(date '+%Y-%m-%d %H:%M:%S')"
  echo "binary:  $BIN ($VERSION)"
  echo "free disk before: $(df -h ${DUERER_EXPORT_ROOT:-$ROOT} | tail -1 | awk '{print $4}')"
  echo "command: $BIN export $* --out $RUN/stage"
  echo
} > $LOG

/usr/bin/time -l $BIN export "$@" --out $RUN/stage > $RUN/export_stdout.txt 2> $RUN/time.txt || { cat $RUN/time.txt; exit 1; }
cat $RUN/export_stdout.txt >> $LOG
{
  echo
  echo "## /usr/bin/time -l"
  grep -E "real|maximum resident|peak memory" $RUN/time.txt
  echo
  echo "## export_stats.json (excerpt)"
  $PY -c "
import json; s=json.load(open('$RUN/stage/export_stats.json'))
for k in ['threads','chunks_requested','chunks_loaded_incl_halo','chunks_exported','chunks_empty','quads','materials','chunk_format','layer_bytes','texture_bytes','y_range_emitted','seconds','chunks_per_second','peak_rss_mb','chunk_errors','chunks_skipped_not_full']:
    print(f'{k}: {s[k]}')
"
  echo "output size: $(du -sh $RUN/stage | cut -f1)"
  echo
  echo "## verify_usd.py"
} >> $LOG
set +e
if [[ $VERIFY == 1 ]]; then
  $PY $HERE/verify_usd.py $RUN/stage/world.usda ${=EXPECT//,/ } > $RUN/verify.txt 2>&1
  VSTATUS=$?
else
  echo "skipped (--no-verify)" > $RUN/verify.txt; VSTATUS=0
fi
set -e
cat $RUN/verify.txt >> $LOG
if [[ $RENDER == 1 ]]; then
  echo "\n## blender" >> $LOG
  "$BLENDER" -b --factory-startup -P $HERE/blender_render.py -- $RUN/stage/world.usda $RUN 32 1280 > $RUN/blender_stdout.txt 2>&1 || true
  grep -E "BLENDER_REPORT|Error|error" $RUN/blender_stdout.txt | head -20 >> $LOG
  grep -E "Time:|Saved:" $RUN/blender_stdout.txt | tail -4 >> $LOG
fi
echo "free disk after: $(df -h ${DUERER_EXPORT_ROOT:-$ROOT} | tail -1 | awk '{print $4}')" >> $LOG
echo $RUN
tail -25 $LOG
exit $VSTATUS
