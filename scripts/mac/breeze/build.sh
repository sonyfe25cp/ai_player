#!/bin/bash
set -euo pipefail
if [[ $# != 1 || "$1" != /* ]]; then
    echo "用法：$0 /绝对路径/breeze-stream" >&2
    exit 2
fi
src="$(cd "$(dirname "$0")" && pwd -P)"
base="$HOME/Models/Xideng-Jingjing"
cpp="$base/cpp"
lib="$cpp/build/third_party/ggml/src"
stage="$(mktemp -d "${TMPDIR:-/tmp}/xideng-preset.XXXXXXXX")"
trap 'rm -f "$stage/presets.inc"; rmdir "$stage"' EXIT

# Extract only literal settings from the installed personal voice pack.
python3 -I - "$base/voice/breeze.py" > "$stage/presets.inc" <<'PY'
import ast, json, pathlib, sys
tree = ast.parse(pathlib.Path(sys.argv[1]).read_text(encoding='utf8'))
styles = next(ast.literal_eval(n.value) for n in tree.body if isinstance(n, ast.Assign)
              and any(isinstance(t, ast.Name) and t.id == 'STYLES' for t in n.targets))
for name in ('natural', 'happy', 'tease', 'shy', 'cling', 'sad'):
    _, scale, instruction = styles[name]
    assert scale in (1, 2) and isinstance(instruction, str)
    seed = {'shy': 7, 'tease': 24, 'sad': 9}.get(name, 42)
    print('{"%s", %.1ff, %d, %s},' %
          (name, scale, seed, json.dumps(instruction, ensure_ascii=False)))
PY
clang++ -std=c++17 -O3 -DNDEBUG -Wall -Wextra \
    -DGGML_BACKEND_SHARED -DGGML_SHARED -DGGML_USE_BLAS -DGGML_USE_CPU -DGGML_USE_METAL \
    -I"$stage" -I"$cpp/include" -I"$cpp/third_party/ggml/include" \
    "$src/stream.cpp" "$cpp/build/libbreeze_core.a" \
    -Wl,-rpath,"$lib" -Wl,-rpath,"$lib/ggml-metal" -Wl,-rpath,"$lib/ggml-blas" \
    -L"$lib" -L"$lib/ggml-metal" -L"$lib/ggml-blas" \
    -lggml -lggml-cpu -lggml-metal -lggml-blas -lggml-base -o "$1"
