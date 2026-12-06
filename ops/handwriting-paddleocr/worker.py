"""Read normalized digital ink and run PP-OCRv6 with character-level CTC decoding."""

import argparse
import hashlib
import json
import math
from pathlib import Path
import socketserver
from string import digits
import time
from unicodedata import name

import numpy as np
import onnxruntime as ort
from PIL import Image, ImageDraw, ImageOps

MODEL_SHA256 = "eef444829dbbe18d7fea59a3f6eb75647518d2b3a9568d27c92e42940204894b"
MAX_FRAME = 384 * 1024
BOARD_HEIGHT = 256
BOARD_PEN_WIDTH = BOARD_HEIGHT * 0.024
MODEL_HEIGHT = 48
MODEL_WIDTH = 320
SPELLING_NON_LETTERS = frozenset(("", *digits, *" -'‘’ʼ‐‑‒–—−./,&+#!?"))


def read_strokes(value):
    if not isinstance(value, list) or not 1 <= len(value) <= 128:
        raise ValueError("Invalid strokes")
    strokes = []
    last_time = -1
    total = 0
    for stroke in value:
        if not isinstance(stroke, list) or not stroke:
            raise ValueError("Invalid stroke")
        total += len(stroke)
        if total > 4096:
            raise ValueError("Too many points")
        points = []
        for point in stroke:
            if not isinstance(point, dict) or point.keys() != {"x", "y", "t"}:
                raise ValueError("Invalid point")
            x, y, timestamp = point["x"], point["y"], point["t"]
            if not all(type(axis) in (int, float) and 0 <= axis <= 8192 for axis in (x, y)):
                raise ValueError("Invalid coordinates")
            if type(timestamp) is not int or not last_time <= timestamp <= 2147483647 or timestamp < 0:
                raise ValueError("Invalid timestamp")
            last_time = timestamp
            points.append((x, y))
        strokes.append(points)
    if not any(len(stroke) > 1 for stroke in strokes):
        raise ValueError("No multipoint stroke")
    return strokes


def render_ink(strokes):
    points = [point for stroke in strokes for point in stroke]
    left = min(x for x, _ in points)
    right = max(x for x, _ in points)
    top = min(y for _, y in points)
    bottom = max(y for _, y in points)
    span = max(right - left, bottom - top, 1)
    scale = min(2, 1600 / span)
    pen = max(1, round(BOARD_PEN_WIDTH * scale))
    pad = pen + 2
    width = round((right - left) * scale) + 2 * pad + 1
    height = round((bottom - top) * scale) + 2 * pad + 1
    image = Image.new("RGB", (width, height), "white")
    draw = ImageDraw.Draw(image)
    for stroke in strokes:
        path = [(round((x - left) * scale) + pad, round((y - top) * scale) + pad)
                for x, y in stroke]
        if len(path) > 1:
            draw.line(path, fill="black", width=pen, joint="curve")
        for x, y in (path[0], path[-1]):
            radius = (pen - 1) / 2
            draw.ellipse((x - radius, y - radius, x + radius, y + radius), fill="black")
    return image


def is_latin_letter(label):
    return len(label) == 1 and label.isalpha() and name(label, "").startswith("LATIN ")


def decode(scores, labels):
    allowed = np.array([
        index for index, label in enumerate(labels)
        if label in SPELLING_NON_LETTERS or is_latin_letter(label)
    ])
    choices = allowed[scores[:, allowed].argmax(axis=1)]
    text = "".join(labels[index] for i, index in enumerate(choices)
                   if index and (i == 0 or choices[i - 1] != index))
    return text if any(map(is_latin_letter, text)) else ""


def model_input(image):
    padding = max(1, round(image.height * 0.04))
    image = ImageOps.expand(image, border=padding, fill="white")
    scaled_width = min(MODEL_WIDTH, math.ceil(MODEL_HEIGHT * image.width / image.height))
    padded_width = max(160, math.ceil(scaled_width / 16) * 16)
    pixels = np.asarray(image.resize((scaled_width, MODEL_HEIGHT), Image.Resampling.BILINEAR),
                        dtype=np.float32)
    tensor = np.zeros((1, 3, MODEL_HEIGHT, padded_width), dtype=np.float32)
    tensor[0, :, :, :scaled_width] = (pixels[:, :, ::-1].transpose(2, 0, 1) / 255 - 0.5) / 0.5
    return tensor


class Recognizer:
    def __init__(self, model):
        with model.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != MODEL_SHA256:
                raise ValueError("Unexpected PaddleOCR model digest")
        options = ort.SessionOptions()
        options.intra_op_num_threads = 3
        self.model = ort.InferenceSession(str(model), options, providers=["CPUExecutionProvider"])
        self.input_name = self.model.get_inputs()[0].name
        self.labels = [""] + self.model.get_modelmeta().custom_metadata_map["character"].split("\n")
        class_count = self.model.get_outputs()[0].shape[-1]
        if len(self.labels) + 1 == class_count:
            self.labels.append(" ")
        if len(self.labels) != class_count:
            raise ValueError("Unexpected PaddleOCR model character set")
        self(Image.new("RGB", (240, 80), "white"))

    def __call__(self, image):
        scores = self.model.run(None, {self.input_name: model_input(image)})[0][0]
        return decode(scores, self.labels).strip()


def recognize_request(request, recognize):
    if not isinstance(request, dict):
        return {"ok": False}
    if request.keys() == {"ping"} and request["ping"] is True:
        return {"ok": True}
    if request.keys() != {"strokes"}:
        return {"ok": False}
    try:
        strokes = read_strokes(request["strokes"])
    except ValueError:
        return {"ok": False}
    return {"ok": True, "text": recognize(render_ink(strokes))}


class RequestHandler(socketserver.BaseRequestHandler):
    def read_frame(self):
        frame = bytearray()
        deadline = time.monotonic() + 0.75
        while len(frame) < MAX_FRAME:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError
            self.request.settimeout(remaining)
            data = self.request.recv(min(8192, MAX_FRAME - len(frame)))
            if not data:
                break
            line, separator, _ = data.partition(b"\n")
            frame.extend(line)
            if separator:
                return json.loads(frame)
        raise ValueError("Incomplete ink request")

    def handle(self):
        try:
            response = recognize_request(self.read_frame(), self.server.recognize)
        except (OSError, ValueError, RecursionError):
            response = {"ok": False}
        self.request.settimeout(0.25)
        self.request.sendall(json.dumps(response, ensure_ascii=False).encode() + b"\n")


class InkServer(socketserver.TCPServer):
    allow_reuse_address = True
    request_queue_size = 8

    def __init__(self, address, recognize):
        self.recognize = recognize
        super().__init__(address, RequestHandler)

    def handle_error(self, request, client_address):
        # Never report input data in worker logs.
        print("PaddleOCR request failed", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--bind", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=18767)
    args = parser.parse_args()
    with InkServer((args.bind, args.port), Recognizer(args.model)) as server:
        print("PaddleOCR ready", flush=True)
        server.serve_forever()
