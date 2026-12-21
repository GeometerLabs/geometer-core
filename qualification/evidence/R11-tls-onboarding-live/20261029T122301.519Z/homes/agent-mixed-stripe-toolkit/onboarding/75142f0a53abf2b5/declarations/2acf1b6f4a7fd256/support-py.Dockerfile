# The example as its README installs it (uv, pyproject dependencies). Its
# dependencies resolve from PyPI (stripe-agent-toolkit, openai-agents), not from
# the pinned toolkit source. Not built by the qualification runs (static entry).
FROM python:3.12-slim
WORKDIR /app
COPY . .
RUN pip install --no-cache-dir --disable-pip-version-check uv && uv pip install --system -r pyproject.toml
