import unittest

import numpy as np
from PIL import Image

import worker


def stroke(coordinates, start=0):
    return [{"x": x, "y": y, "t": start + i} for i, (x, y) in enumerate(coordinates)]


class HandwritingWorkerTests(unittest.TestCase):
    def test_rejects_invalid_coordinates_before_inference(self):
        result = worker.recognize_request(
            {"strokes": [stroke([(20, 10), (float("nan"), 50)])]},
            lambda _: self.fail("Invalid ink reached inference"),
        )
        self.assertEqual(result, {"ok": False})

    def test_white_space_between_strokes_does_not_become_ink(self):
        image = worker.render_ink([[(10, 10), (10, 100)], [(75, 15), (75, 110)]])
        ink = np.asarray(image)[:, :, 0] < 128
        self.assertTrue(ink[:, :image.width // 3].any())
        self.assertTrue(ink[:, -image.width // 3:].any())
        self.assertFalse(ink[:, image.width // 3:-image.width // 3].any())

    def test_short_words_use_a_narrow_onnx_input(self):
        tensor = worker.model_input(Image.new("RGB", (140, 60), "white"))
        self.assertEqual(tensor.shape, (1, 3, 48, 160))

    def test_decodes_repeated_letters_only_when_separated_by_blank(self):
        indices = (0, 2, 2, 0, 2, 1, 1)
        scores = np.eye(3)[list(indices)]
        self.assertEqual(worker.decode(scores, ["", "e", "l"]), "lle")

    def test_decodes_english_letters_when_a_han_character_scores_higher(self):
        scores = np.array([
            [0.10, 0.85, 0.05],
            [0.05, 0.60, 0.35],
            [0.95, 0.02, 0.03],
        ])
        self.assertEqual(worker.decode(scores, ["", "厂", "F"]), "F")

    def test_decodes_supported_spelling_forms(self):
        for text in ("café", "3-D", "C++", "B&B", "It's Alice’s e-mail"):
            with self.subTest(text=text):
                labels = ["", *dict.fromkeys(text)]
                indices = [index for char in text for index in (labels.index(char), 0)]
                self.assertEqual(worker.decode(np.eye(len(labels))[indices], labels), text)

    def test_returns_no_candidate_without_a_latin_letter(self):
        scores = np.eye(4)[[1, 2, 3]]
        self.assertEqual(worker.decode(scores, ["", "3", "-", "7"]), "")

    def test_worker_does_not_replace_out_of_vocabulary_text(self):
        ink = [
            stroke([(20, 10), (30, 50), (40, 10)]),
            stroke([(50, 10), (50, 45)], start=3),
        ]
        response = worker.recognize_request({"strokes": ink}, lambda image: "nunber")
        self.assertEqual(response, {"ok": True, "text": "nunber"})

    def test_ping_uses_the_same_health_response_as_the_existing_worker(self):
        self.assertEqual(worker.recognize_request({"ping": True}, None), {"ok": True})


if __name__ == "__main__":
    unittest.main()
