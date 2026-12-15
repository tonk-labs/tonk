#!/usr/bin/env python3
"""Score a draft against passages using a local all-MiniLM-L6-v2 ONNX model."""
import json
import os
from pathlib import Path
import sys

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer

model = Path(os.environ["NOTION_MINILM_DIR"])
tokenizer = Tokenizer.from_file(str(model / "tokenizer.json"))
tokenizer.enable_truncation(max_length=256)
tokenizer.enable_padding()
options = ort.SessionOptions()
options.intra_op_num_threads = 2
session = ort.InferenceSession(str(model / "model.onnx"), options, providers=["CPUExecutionProvider"])


def embed(texts):
    tokens = tokenizer.encode_batch(texts)
    inputs = {
        name: np.asarray([getattr(token, key) for token in tokens], dtype=np.int64)
        for name, key in (("input_ids", "ids"), ("attention_mask", "attention_mask"), ("token_type_ids", "type_ids"))
    }
    hidden = session.run(None, inputs)[0]
    mask = inputs["attention_mask"][:, :, None]
    pooled = (hidden * mask).sum(axis=1) / mask.sum(axis=1)
    return pooled / np.linalg.norm(pooled, axis=1, keepdims=True)


query, passages = json.load(sys.stdin)
vector = embed([query])[0]
scores = []
for start in range(0, len(passages), 16):
    scores.extend((embed(passages[start:start + 16]) @ vector).tolist())
json.dump(scores, sys.stdout)
