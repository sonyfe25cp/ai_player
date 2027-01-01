// One strictly serial request at a time on inherited pipes. The client must
// drain through the zero length terminator even after cancelling with "!\n".
#include "breeze/audio.h"
#include "breeze/generation.h"
#include "breeze/voice.h"
#include <algorithm>
#include <clocale>
#include <cmath>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cwchar>
#include <cwctype>
#include <poll.h>
#include <unistd.h>

namespace {
struct Style {
    const char *name;
    float scale;
    int seed;
    const char *instruction;
};
constexpr Style styles[] = {
#include "presets.inc"
};

bool readLine(std::string &line) {
    line.clear();
    for (;;) {
        int c = std::getc(stdin);
        if (c == EOF) return false;
        if (c == '\n') return true;
        // Eight bytes of style and delimiter, up to 80 UTF-8 scalars.
        if (line.size() < 329) line.push_back(static_cast<char>(c));
    }
}

bool valid(const std::string &s) {
    std::mbstate_t state{};
    bool spoken = false;
    size_t count = 0;
    for (size_t i = 0; i < s.size();) {
        wchar_t c;
        const size_t n = std::mbrtowc(&c, s.data() + i, s.size() - i, &state);
        if (n == 0 || n > s.size() - i || !std::iswprint(c) || ++count > 80) return false;
        spoken |= std::iswalnum(c) != 0;
        i += n;
    }
    return spoken;
}

// Poll between GPU frames, including while the next chunk is still building.
// A second ordinary line, if pipelined, belongs to the next invocation.
bool cancelled() {
    pollfd input{STDIN_FILENO, POLLIN, 0};
    if (poll(&input, 1, 0) <= 0) return false;
    const int c = std::getc(stdin);
    if (c == EOF) return true;
    if (c != '!') {
        std::ungetc(c, stdin);
        return false;
    }
    return std::getc(stdin) == '\n';
}

void chunk(FILE *out, const std::vector<uint8_t> &pcm) {
    const uint32_t n = static_cast<uint32_t>(pcm.size());
    static_assert(__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__);
    if (std::fwrite(&n, sizeof(n), 1, out) != 1 ||
        (n && std::fwrite(pcm.data(), 1, n, out) != n) || std::fflush(out) != 0)
        std::_Exit(1);
}

void speak(FILE *out, breeze::BreezeModel &model, breeze::GenPool &pool,
           const breeze::Voice &ref, const std::string &line) {
    auto separator = line.find('\t');
    if (separator == std::string::npos) return;
    const auto name = line.substr(0, separator);
    const auto style = std::find_if(std::begin(styles), std::end(styles),
                                    [&](const Style &v) { return v.name == name; });
    if (style == std::end(styles)) return;
    breeze::GenRequest req;
    req.text = line.substr(separator + 1);
    const bool preheat = out == nullptr;
    if (!valid(req.text) || (!preheat && cancelled())) return;
    req.cfg_scale = style->scale;
    req.seed = style->seed;
    if (*style->instruction) req.instruction = style->instruction;
    req.chunk_first = 2;
    req.chunk_max = 6;
    req.max_new_tokens = std::min(preheat ? 4 : 750, model.cfg.max_new_tokens);
    breeze::GenTimings timing;
    breeze::PlayClock clock;
    auto send = [&](const float *samples, int n) {
        if (preheat) return false; // discard the first buffer including its header
        if (n <= 0 || !std::all_of(samples, samples + n,
                                   [](float x) { return std::isfinite(x); })) return false;
        chunk(out, breeze::to_pcm16(samples, n));
        return true;
    };
    // Keep the expensive decoder graphs, reset the clock, random seed and
    // reference on every request, including after an interrupted utterance.
    breeze::SpeechJob job(model, pool, req, req.text, {ref.codes, ref.frames, ref.text},
                          req.seed, send, timing, std::chrono::steady_clock::now(), clock);
    job.start();
    const std::vector<breeze::SpeechJob *> batch{&job};
    while (job.wants_frame()) {
        if (!preheat && cancelled()) {
            job.abandon();
            return;
        }
        breeze::step_jobs(model, pool, batch);
    }
    job.finish();
}
} // namespace

int main() {
    // Keep any native library diagnostics out of the binary protocol.
    std::signal(SIGPIPE, SIG_DFL);
    FILE *out = fdopen(dup(STDOUT_FILENO), "wb");
    if (!out || !std::freopen("/dev/null", "w", stdout) ||
        !std::freopen("/dev/null", "w", stderr) ||
        !std::setlocale(LC_CTYPE, "en_US.UTF-8")) return 1;
    std::setbuf(stdin, nullptr);
    const char *home = std::getenv("HOME");
    if (!home || *home != '/') return 2;
    const std::string root = std::string(home) + "/Models/Xideng-Jingjing/";
    breeze::Voice ref;
    breeze::BreezeModel model;
    if (!breeze::load_voice(root + "voices/xie.breeze", ref) ||
        !model.load(root + "models/q8/breeze-tts-2-q8_0.gguf", true) ||
        model.cfg.sample_rate != 24000 || ref.sample_rate != model.cfg.sample_rate ||
        model.cfg.num_codebooks != ref.n_codebooks || ref.text.empty() || ref.frames <= 0)
        return 2;
    breeze::GenPool pool;
    // Metal may compile kernels on first synthesis. Exercise the whole path
    // while idle. Never consume input or send output during this short pass.
    pollfd pending{STDIN_FILENO, POLLIN, 0};
    if (poll(&pending, 1, 0) == 0) {
        speak(nullptr, model, pool, ref, "natural\t准备好了。");
        pool.step_ms.clear(); // pipeline compilation is not a playback speed sample
    }
    std::string line;
    while (readLine(line)) {
        if (line == "!") continue; // cancellation after the previous terminator
        speak(out, model, pool, ref, line);
        chunk(out, {});
    }
    pool.free();
    model.free();
    return 0;
}
