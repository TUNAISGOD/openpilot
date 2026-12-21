"""Prepare and compare the APK 98 or APK 100 r2 ONNX and its TensorRT build input."""

import argparse
import json
from pathlib import Path
import shutil
import sys
import tempfile

import numpy as np
import onnx
import onnxruntime as ort

sys.path.insert(0, str(Path(__file__).resolve().parent))
from graphs import identify, sha256


FUNCTION = ("org.tinygrad", "Contiguous")
STATE = {
    "state_img_q": "next_state_img_q",
    "state_desire_q": "next_state_desire_q",
    "state_feat_q": "next_state_feat_q",
    "state_map_features_q": "next_state_map_features_q",
    "state_navigation_features_q": "next_state_navigation_features_q",
}
INPUT_DTYPES = {"tensor(uint8)": np.uint8, "tensor(float)": np.float32, "tensor(float16)": np.float16}


def build_input(source: Path, destination: Path, jetlink_images: bool = False) -> None:
    model = onnx.load(source, load_external_data=False)
    if [(fn.domain, fn.name) for fn in model.functions] != [FUNCTION]:
        raise ValueError("Unexpected ONNX function list")
    function = model.functions[0]
    if len(function.node) != 1 or (function.node[0].domain, function.node[0].op_type) != ("", "Identity"):
        raise ValueError("Contiguous does not contain the expected ONNX Identity")
    identity = function.node[0]
    if (list(identity.input), list(identity.output)) != (list(function.input), list(function.output)):
        raise ValueError("Contiguous does not forward its input directly")
    calls = [node for node in model.graph.node if (node.domain, node.op_type) == FUNCTION]
    if len(calls) != 1 or calls[0].attribute or len(calls[0].input) != 1 or len(calls[0].output) != 1:
        raise ValueError("Unexpected Contiguous call signature")
    calls[0].domain = ""
    calls[0].op_type = "Identity"
    del model.functions[:]
    if any(node.domain for node in model.graph.node):
        raise ValueError("TensorRT input still contains a custom function or operation")
    for index, opset in enumerate(model.opset_import):
        if opset.domain == FUNCTION[0]:
            del model.opset_import[index]
            break
    if jetlink_images:
        sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "third_party" / "jetlink"))
        from jetlink.onnx_patch import patch_uint8_inputs

        patch_uint8_inputs(model)
    onnx.checker.check_model(model, full_check=True)
    onnx.save_model(model, destination)


def reference_outputs(path: Path) -> tuple[list, list, list[dict[str, np.ndarray]]]:
    options = ort.SessionOptions()
    options.intra_op_num_threads = 4
    options.inter_op_num_threads = 1
    options.log_severity_level = 3
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_DISABLE_ALL
    session = ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])
    inputs = session.get_inputs()
    outputs = session.get_outputs()
    input_spec = [(item.name, item.type, item.shape) for item in inputs]
    output_spec = [(item.name, item.type, item.shape) for item in outputs]
    rng = np.random.default_rng(98)
    feed = {
        name: np.zeros(shape, dtype=INPUT_DTYPES[kind])
        for name, kind, shape in input_spec
    }
    results = []
    for frame in range(6):
        if frame in (0, 5):
            for name in STATE:
                feed[name].fill(0)
        feed["new_img"][:] = rng.integers(0, 256, feed["new_img"].shape, dtype=np.uint8)
        feed["traffic_convention"][0, 0] = 1
        feed["desire"].fill(0)
        feed["nav_map"].fill(0)
        feed["navigation"].fill(0)
        if frame in (2, 3):
            feed["desire"][3] = 1
            feed["nav_map"][0, 0, 100:164, 121:128] = 1
            feed["navigation"][0, 10] = 1
            feed["navigation"][0, 46] = 0.2
        result = dict(zip((item.name for item in outputs), session.run(None, feed), strict=True))
        if not all(np.isfinite(value).all() for value in result.values()):
            raise ValueError(f"Non-finite output at frame {frame}")
        results.append(result)
        for input_name, output_name in STATE.items():
            feed[input_name] = result[output_name].copy()
    return input_spec, output_spec, results


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="Original ONNX from APK Get")
    parser.add_argument("output", type=Path, help="New folder for the two ONNX files and build metadata")
    parser.add_argument("--jetlink-images", action="store_true", help="Use Jetlink's exact FP16 image queue")
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    output = args.output.resolve()
    if output.exists():
        parser.error(f"Output already exists: {output}")
    try:
        graph = identify(source)
    except ValueError as error:
        parser.error(str(error))
    onnx.checker.check_model(source, full_check=True)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".apk-noo-", dir=output.parent) as staging_dir:
        bundle = Path(staging_dir) / "bundle"
        bundle.mkdir()
        original = bundle / f"{graph.stem}.onnx"
        basename = "orin-build" if args.jetlink_images else "trt-input"
        candidate = bundle / f"{graph.stem}.{basename}.onnx"
        shutil.copyfile(source, original)
        if sha256(original) != graph.spec["sha256"]:
            raise ValueError("Staged source did not match the APK digest")
        build_input(original, candidate, jetlink_images=args.jetlink_images)
        input_spec, output_spec, expected = reference_outputs(original)
        candidate_inputs, candidate_outputs, actual = reference_outputs(candidate)
        def expected_types(spec, images):
            return [
                (name, "tensor(float16)" if args.jetlink_images and name in images else dtype, shape)
                for name, dtype, shape in spec
            ]

        if (
            expected_types(input_spec, {"new_img", "state_img_q"}) != candidate_inputs
            or expected_types(output_spec, {"next_state_img_q"}) != candidate_outputs
        ):
            raise ValueError("Inlining unexpectedly changed the ONNX inputs or outputs")
        for frame, (before, after) in enumerate(zip(expected, actual, strict=True)):
            for name, value in before.items():
                if not np.array_equal(value, after[name]):
                    max_abs = float(np.max(np.abs(value.astype(np.float64) - after[name])))
                    raise ValueError(f"ONNX Runtime mismatch at frame {frame} for {name}, max abs {max_abs}")
        changes = "Inline org.tinygrad::Contiguous as its declared Identity"
        if args.jetlink_images:
            changes += " and retype the byte-preserving image queue to FP16 using Jetlink"
        report = {
            "profile": graph.profile,
            "spec_sha256": graph.spec_sha,
            "source": {"file": original.name, "bytes": graph.spec["nbytes"], "sha256": graph.spec["sha256"]},
            "tensorrt_build_input": {
                "file": candidate.name,
                "bytes": candidate.stat().st_size,
                "sha256": sha256(candidate),
                "changes": changes,
            },
            "inputs": input_spec,
            "outputs": output_spec,
            "tensorrt_inputs": candidate_inputs,
            "tensorrt_outputs": candidate_outputs,
            "cpu_smoke_test": {"frames": len(expected), "exact_output_matches": True},
            "jetson_engine": None,
        }
        (bundle / "model.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        bundle.rename(output)
    print(output)


if __name__ == "__main__":
    main()
