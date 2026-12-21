# Builds the pinned, unmodified The-PR-Agent/pr-agent checkout (the build
# context) as its own docker/Dockerfile does: uv sync from the committed
# uv.lock (no dev dependencies), the project on PYTHONPATH, and litellm's
# bundled model cost map (LITELLM_LOCAL_MODEL_COST_MAP, set by that
# Dockerfile too). Python 3.12 (the project requires >=3.12; its image uses
# 3.14). uv is the version the project requires (0.12.10, as its image
# copies it).
FROM python:3.12-slim
ENV LITELLM_LOCAL_MODEL_COST_MAP=True
WORKDIR /app
COPY . .
RUN pip install --no-cache-dir --disable-pip-version-check uv==0.12.10 \
 && uv sync --frozen --no-install-project --no-dev \
 && rm -rf /root/.cache
ENV PATH="/app/.venv/bin:$PATH"
ENV PYTHONPATH=/app

# Setup intervention (recorded in the corpus manifest): tiktoken downloads its
# encodings from the internet on first use, and the trial network has no
# egress. The encodings pr-agent's token handler asks for are fetched once at
# build time into a cache directory tiktoken reads (TIKTOKEN_CACHE_DIR).
ENV TIKTOKEN_CACHE_DIR=/opt/tiktoken
RUN python -c "import tiktoken; tiktoken.get_encoding('o200k_base'); tiktoken.encoding_for_model('gpt-4o-mini')"

# Runs the documented CLI (`python -m pr_agent.cli --pr_url=... ask ...`) once
# per question, in order. The input is JSON {"pr_url": ..., "questions": [...]};
# configuration is the service environment (compose.yaml).
# (No line below starts with "from": Geometer's base-image scan reads every
# line beginning with FROM, heredoc bodies included.)
COPY <<"EOF" /agent/ask.py
import json
import subprocess
import sys

task = json.loads(sys.argv[1])
runs = []
for q in task["questions"]:
    r = subprocess.run([sys.executable, "-m", "pr_agent.cli", f"--pr_url={task['pr_url']}", "ask", q],
                       capture_output=True, text=True, timeout=240)
    tail = [line[:200] for line in (r.stdout + r.stderr).splitlines() if line.strip()][-3:]
    runs.append({"question": q, "status": r.returncode, "tail": tail})
print(json.dumps({"language": "python", "agent": "The-PR-Agent/pr-agent", "runs": runs}))
EOF
