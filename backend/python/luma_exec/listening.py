"""Short, explicitly requested auditions of the current track or processed samples."""
import base64
import io
import math
import wave
from fractions import Fraction

import numpy as np

RATE = 24_000
MAX_SECONDS = 30


class Listener:
    def __init__(self, namespace, host_call):
        self.namespace = namespace
        self.host_call = host_call

    def emit(self, samples, sample_rate_hz, *, speed=1.0):
        """Audition float samples shaped [frames] or [frames, channels]."""
        from scipy.signal import resample_poly

        x = np.asarray(samples)
        if (x.ndim not in (1, 2) or not x.size or not np.issubdtype(x.dtype, np.floating)
                or (x.ndim == 2 and x.shape[1] > 8)):
            raise ValueError("expected floating point samples [frames] or [frames, channels]")
        if not 8000 <= sample_rate_hz <= 384000 or not 0.25 <= speed <= 4:
            raise ValueError("use a rate of 8000–384000 Hz and speed of 0.25–4")
        if len(x) > MAX_SECONDS * sample_rate_hz * speed:
            raise ValueError("choose a shorter excerpt (30 seconds maximum after speed change)")
        if not np.isfinite(x).all():
            raise ValueError("samples must be finite")
        if x.ndim == 2:
            x = x.mean(axis=1)
        ratio = Fraction(RATE / (float(sample_rate_hz) * speed)).limit_denominator(4096)
        y = resample_poly(x, ratio.numerator, ratio.denominator)[:MAX_SECONDS * RATE]
        pcm = np.rint(np.clip(y, -1, 1) * 32767).astype("<i2")
        buf = io.BytesIO()
        with wave.open(buf, "wb") as wav:
            wav.setparams((1, 2, RATE, 0, "NONE", "NONE"))
            wav.writeframes(pcm.tobytes())
        self.host_call("audio.emit", base64.b64encode(buf.getvalue()).decode("ascii"))
        print(f"Audio excerpt ({len(pcm) / RATE:.3f}s at {speed:g}x)")

    def listen(self, span, *, stem="mix", speed=1.0):
        """Audition a half-open musical range or a pair of absolute seconds."""
        if stem not in ("mix", "bass", "drums", "other", "vocals", "rest"):
            raise ValueError("choose mix, bass, drums, other, vocals or rest")
        signal = self.namespace.audio[stem]
        rate = signal.sample_rate_hz
        if isinstance(span, str):
            start, end = map(self.namespace.track.seconds_at, span.split("-"))
        else:
            start, end = span
        if not (math.isfinite(start) and math.isfinite(end) and 0 <= start < end):
            raise ValueError("expected an increasing range within the track")
        a, b = round(start * rate), round(end * rate)
        if b > len(signal.values) or a >= b:
            raise ValueError("excerpt is empty or outside the track")
        print(f"{stem} {span} [{start:.3f}, {end:.3f})s")
        self.emit(signal.values[a:b], rate, speed=speed)

    def compare(self, spans, *, stem="mix", speed=1.0):
        """Return separate excerpts in order with the same gain."""
        for span in spans:
            self.listen(span, stem=stem, speed=speed)
