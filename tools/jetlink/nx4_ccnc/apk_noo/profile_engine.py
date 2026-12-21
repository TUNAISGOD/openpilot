"""Measure the exact APK NOO plan independently of live Jetlink."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import time

import numpy as np


def summary(values):
    values = np.asarray(values)
    return {
        "median_ms": round(float(np.median(values)), 3),
        "p95_ms": round(float(np.quantile(values, 0.95)), 3),
        "max_ms": round(float(np.max(values)), 3),
        "at_or_over_50_ms": int(np.count_nonzero(values >= 50)),
    }


def run(plan: Path, runtime: Path, overlay: Path, *, frames: int, feedback: str):
    sys.path.insert(0, str(runtime))
    from jetlink.server.backends import trt

    trt.__path__ = [str(overlay), *trt.__path__]
    from jetlink.server.backends.trt import cudart
    from jetlink.server.backends.trt.engine import TrtEngine

    engine = TrtEngine(str(plan))
    events = []
    graph_launch = cudart.graph_launch
    try:
        pairs = {name: "next_" + name for name in engine.inputs if name.startswith("state_")}
        engine.configure_state_feedback(pairs)
        use_device = engine.device_state is not None
        if use_device != (feedback == "device"):
            raise ValueError("Unexpected TensorRT feedback mode")
        for name in engine.inputs:
            engine.host_input(name).fill(0)
        engine.host_input("traffic_convention")[0, 0] = 1
        warm = engine.warm()
        if engine.graph_exec is None:
            raise RuntimeError("Expected CUDA graph capture")

        rt = cudart._rt
        for _ in range(2):
            events.append(cudart.check(rt.cudaEventCreateWithFlags(0)))

        def timed_graph_launch(graph, stream):
            cudart.event_record(events[0], stream)
            graph_launch(graph, stream)
            cudart.event_record(events[1], stream)

        # This process owns one isolated engine. Record the trailing event
        # before the engine waits for the reply or inspects its output.
        cudart.graph_launch = timed_graph_launch
        rng = np.random.default_rng(98)
        images = [rng.integers(0, 256, engine.host_input("new_img").shape, dtype=np.uint8) for _ in range(16)]
        reply_ms, stream_ms, frame_ms = [], [], []

        for frame in range(20 + frames):
            start = time.perf_counter()
            engine.host_input("new_img")[:] = images[frame % len(images)]
            output = engine.run()
            if use_device:
                engine.device_state.validate()
            if not all(np.isfinite(value).all() for value in output.values()):
                raise FloatingPointError(f"Non-finite output at frame {frame}")
            elapsed = (time.perf_counter() - start) * 1000
            # The normal reply event precedes trailing device feedback. Record
            # that work here without including the extra fence in frame_ms.
            cudart.event_sync(events[1])
            if frame >= 20:
                reply_ms.append(engine.last_gpu_us / 1000)
                stream_ms.append(cudart.check(rt.cudaEventElapsedTime(*events)))
                frame_ms.append(elapsed)
            delay = 0.05 - (time.perf_counter() - start)
            if delay > 0:
                time.sleep(delay)
        return {
            "warmup": warm,
            "frames": frames,
            "feedback": feedback,
            "reply": summary(reply_ms),
            "cuda_stream": summary(stream_ms),
            "host_frame": summary(frame_ms),
        }
    finally:
        cudart.graph_launch = graph_launch
        for event in events:
            cudart.event_destroy(event)
        engine.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", type=Path)
    parser.add_argument("sha256")
    parser.add_argument("runtime", type=Path)
    parser.add_argument("overlay", type=Path)
    parser.add_argument("--frames", type=int, default=120)
    parser.add_argument("--feedback", choices=("device", "host"), required=True)
    args = parser.parse_args()
    if args.frames <= 0:
        parser.error("--frames must be positive")
    digest = hashlib.sha256()
    with args.plan.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    if digest.hexdigest() != args.sha256:
        parser.error("TensorRT plan SHA-256 mismatch")
    os.environ["CARROT_TRT_DEVICE_STATE"] = "1" if args.feedback == "device" else "0"
    print(json.dumps(run(args.plan, args.runtime, args.overlay, frames=args.frames, feedback=args.feedback)))


if __name__ == "__main__":
    main()
