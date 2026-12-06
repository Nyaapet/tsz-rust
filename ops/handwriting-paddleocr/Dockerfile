FROM python:3.13-slim-bookworm@sha256:f0fa218d5b06f9b9235024fa061cde2cb141f726de52134471053d2d9b5324a3

WORKDIR /app
COPY requirements.txt .
RUN python -m pip install --no-cache-dir --require-hashes --only-binary=:all: -r requirements.txt
ADD --checksum=sha256:eef444829dbbe18d7fea59a3f6eb75647518d2b3a9568d27c92e42940204894b https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6/rec/PP-OCRv6_rec_medium.onnx /app/model.onnx
RUN chmod 0444 /app/model.onnx
COPY worker.py /app/worker.py

USER 65534:65534
ENV PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
EXPOSE 18767
ENTRYPOINT ["python", "/app/worker.py", "--model", "/app/model.onnx"]
