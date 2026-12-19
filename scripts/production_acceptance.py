#!/usr/bin/env python3
"""CyberStrikeAI 生产验收：健康、鉴权、负载、稳定性、备份与可选真实 Runtime 链路。"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import secrets
import ssl
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path


class AcceptanceFailure(RuntimeError):
    pass


class Client:
    def __init__(self, base_url: str, timeout: float, insecure: bool, token: str | None = None,
                 metrics_token: str | None = None) -> None:
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self.context = ssl._create_unverified_context() if insecure else None
        self.token = token
        self.metrics_token = metrics_token

    def request(
        self,
        method: str,
        path: str,
        *,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
        auth: bool = True,
        metrics: bool = False,
    ) -> tuple[int, dict[str, str], bytes, float]:
        url = f"{self.base_url}{path}"
        request_headers = dict(headers or {})
        if auth and self.token:
            request_headers["Authorization"] = f"Bearer {self.token}"
        if metrics and self.metrics_token:
            request_headers["Authorization"] = f"Bearer {self.metrics_token}"
        request = urllib.request.Request(url, data=body, headers=request_headers, method=method)
        started = time.perf_counter()
        try:
            with urllib.request.urlopen(request, timeout=self.timeout, context=self.context) as response:
                payload = response.read()
                elapsed = (time.perf_counter() - started) * 1000
                return response.status, dict(response.headers), payload, elapsed
        except urllib.error.HTTPError as error:
            payload = error.read()
            elapsed = (time.perf_counter() - started) * 1000
            return error.code, dict(error.headers), payload, elapsed
        except (urllib.error.URLError, TimeoutError, OSError) as error:
            raise AcceptanceFailure(f"{method} {path} failed: {error}") from error

    def json_request(
        self,
        method: str,
        path: str,
        payload: dict | None = None,
        **kwargs,
    ) -> tuple[int, dict, float]:
        body = json.dumps(payload).encode("utf-8") if payload is not None else None
        headers = {"Accept": "application/json"}
        if body is not None:
            headers["Content-Type"] = "application/json"
        status, _, response_body, elapsed = self.request(
            method,
            path,
            body=body,
            headers=headers,
            **kwargs,
        )
        try:
            decoded = json.loads(response_body.decode("utf-8")) if response_body else {}
        except json.JSONDecodeError as error:
            raise AcceptanceFailure(
                f"{method} {path} returned HTTP {status} with non-JSON body"
            ) from error
        return status, decoded, elapsed


def require_status(step: str, status: int, body: bytes | dict | str) -> None:
    if 200 <= status < 300:
        return
    detail = body.decode("utf-8", "replace") if isinstance(body, bytes) else json.dumps(body, ensure_ascii=False)
    raise AcceptanceFailure(f"{step} failed with HTTP {status}: {detail[:500]}")


def percentile(values: list[float], ratio: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, int(round((len(ordered) - 1) * ratio))))
    return ordered[index]


def header_value(headers: dict[str, str], name: str) -> str:
    needle = name.lower()
    for key, value in headers.items():
        if key.lower() == needle:
            return value
    return ""


def run_check(checks: list[dict], name: str, fn) -> object:
    started = time.perf_counter()
    try:
        detail = fn()
    except Exception as error:  # noqa: BLE001 - report every production acceptance failure
        checks.append({
            "name": name,
            "status": "failed",
            "duration_ms": round((time.perf_counter() - started) * 1000, 2),
            "error": str(error),
        })
        return None
    checks.append({
        "name": name,
        "status": "passed",
        "duration_ms": round((time.perf_counter() - started) * 1000, 2),
        "detail": detail,
    })
    return detail


def multipart_body(fields: dict[str, str], file_name: str, file_bytes: bytes) -> tuple[bytes, str]:
    boundary = f"----csai-acceptance-{secrets.token_hex(8)}"
    parts: list[bytes] = []
    for key, value in fields.items():
        parts.append(
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="{key}"\r\n\r\n'
            f"{value}\r\n".encode("utf-8")
        )
    parts.append(
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="file"; filename="{file_name}"\r\n'
        "Content-Type: application/octet-stream\r\n\r\n".encode("utf-8")
        + file_bytes
        + f"\r\n--{boundary}--\r\n".encode("utf-8")
    )
    return b"".join(parts), boundary


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", default=os.environ.get("CSAI_BASE_URL", "http://127.0.0.1:8080"))
    parser.add_argument("--username", default=os.environ.get("CSAI_ACCEPTANCE_USERNAME", "admin"))
    parser.add_argument("--password", default=os.environ.get("CSAI_ACCEPTANCE_PASSWORD", ""))
    parser.add_argument("--insecure", action="store_true", help="跳过本地自签 TLS 校验")
    parser.add_argument("--timeout", type=float, default=20.0)
    parser.add_argument("--requests", type=int, default=100, help="负载测试请求数")
    parser.add_argument("--concurrency", type=int, default=16)
    parser.add_argument("--max-p95-ms", type=float, default=2000.0)
    parser.add_argument("--provider-smoke", action="store_true", help="通过当前服务默认模型执行一次真实 Runtime 对话")
    parser.add_argument("--skip-backup", action="store_true")
    parser.add_argument("--backup-passphrase", default=os.environ.get("CSAI_BACKUP_PASSPHRASE", ""))
    parser.add_argument("--output", default="", help="把验收结果写入 JSON 文件")
    args = parser.parse_args()

    if not args.password:
        parser.error("必须通过 --password 或 CSAI_ACCEPTANCE_PASSWORD 提供登录密码")

    checks: list[dict] = []
    client = Client(
        args.base_url,
        args.timeout,
        args.insecure,
        metrics_token=os.environ.get("CSAI_METRICS_TOKEN"),
    )

    def health() -> dict:
        status, body, elapsed = client.json_request("GET", "/healthz", auth=False)
        require_status("healthz", status, body)
        return {"status": body.get("status"), "latency_ms": round(elapsed, 2)}

    def readiness() -> dict:
        status, body, elapsed = client.json_request("GET", "/readyz", auth=False)
        require_status("readyz", status, body)
        if body.get("status") != "ready" or body.get("database") != "ok":
            raise AcceptanceFailure(f"unexpected readiness payload: {body}")
        return {"status": body.get("status"), "latency_ms": round(elapsed, 2)}

    def metrics() -> dict:
        status, _, body, _ = client.request("GET", "/metrics", auth=False, metrics=True)
        require_status("metrics", status, body)
        text = body.decode("utf-8", "replace")
        required = ["csai_up 1", "csai_db_up 1", "csai_http_requests_total "]
        missing = [marker for marker in required if marker not in text]
        if missing:
            raise AcceptanceFailure(f"metrics missing markers: {missing}")
        return {"bytes": len(body)}

    def authenticate() -> dict:
        status, body, _ = client.json_request(
            "POST",
            "/api/auth/login",
            {"username": args.username, "password": args.password},
            auth=False,
        )
        require_status("login", status, body)
        token = body.get("token")
        if not token:
            raise AcceptanceFailure("login response did not include a token")
        client.token = token
        return {"username": args.username, "permissions": len(body.get("permissions") or [])}

    def missions() -> dict:
        status, body, _ = client.json_request("GET", "/api/runtime/missions?limit=10")
        require_status("runtime missions", status, body)
        if not isinstance(body.get("missions"), list):
            raise AcceptanceFailure("mission list response did not include missions[]")
        return {"count": body.get("count", len(body["missions"]))}

    def load() -> dict:
        started = time.perf_counter()
        latencies: list[float] = []
        failures: list[str] = []

        def one(index: int) -> tuple[bool, float, str]:
            try:
                status, body, elapsed = client.json_request(
                    "GET",
                    f"/healthz?acceptance={index}",
                    auth=False,
                )
                return status == 200 and body.get("status") == "ok", elapsed, ""
            except Exception as error:  # noqa: BLE001
                return False, 0.0, str(error)

        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.concurrency)) as pool:
            for ok, elapsed, error in pool.map(one, range(max(1, args.requests))):
                latencies.append(elapsed)
                if not ok:
                    failures.append(error or "unexpected response")
        if failures:
            raise AcceptanceFailure(f"{len(failures)} load requests failed; first error: {failures[0]}")
        summary = {
            "requests": len(latencies),
            "concurrency": max(1, args.concurrency),
            "success_rate": 1.0,
            "p50_ms": round(percentile(latencies, 0.50), 2),
            "p95_ms": round(percentile(latencies, 0.95), 2),
            "max_ms": round(max(latencies), 2),
            "elapsed_ms": round((time.perf_counter() - started) * 1000, 2),
        }
        if summary["p95_ms"] > args.max_p95_ms:
            raise AcceptanceFailure(
                f"p95 latency {summary['p95_ms']} ms exceeded limit {args.max_p95_ms} ms"
            )
        return summary

    def provider_smoke() -> dict:
        if not args.provider_smoke:
            return {"skipped": True, "reason": "pass --provider-smoke to execute the configured default model"}
        status, body, elapsed = client.json_request(
            "POST",
            "/api/runtime/chat",
            {
                "message": "This is a production acceptance probe. Reply with exactly OK.",
                "model": None,
            },
        )
        require_status("provider smoke", status, body)
        if not body.get("conversationId") or not body.get("assistantMessage"):
            raise AcceptanceFailure("provider smoke did not return a completed assistant message")
        return {
            "conversation_id": body.get("conversationId"),
            "run_id": body.get("runId"),
            "stop_reason": body.get("stopReason"),
            "latency_ms": round(elapsed, 2),
        }

    def backup_roundtrip() -> dict:
        if args.skip_backup:
            return {"skipped": True}
        passphrase = args.backup_passphrase or secrets.token_urlsafe(24)
        status, headers, archive, elapsed = client.request(
            "POST",
            "/api/config/backup/export",
            body=json.dumps({"passphrase": passphrase}).encode("utf-8"),
            headers={"Content-Type": "application/json", "Accept": "application/octet-stream"},
        )
        require_status("backup export bytes", status, archive)
        if not archive.startswith(b"CSAIBKP1"):
            raise AcceptanceFailure("backup archive does not start with CSAIBKP1")
        multipart, boundary = multipart_body(
            {"passphrase": passphrase},
            "acceptance.csai-backup",
            archive,
        )
        status, _, inspect_body, inspect_elapsed = client.request(
            "POST",
            "/api/config/backup/inspect",
            body=multipart,
            headers={
                "Content-Type": f"multipart/form-data; boundary={boundary}",
                "Accept": "application/json",
            },
        )
        try:
            inspected = json.loads(inspect_body.decode("utf-8"))
        except json.JSONDecodeError:
            inspected = {"raw": inspect_body.decode("utf-8", "replace")[:500]}
        require_status("backup inspect", status, inspected)
        manifest = inspected.get("manifest") or {}
        if manifest.get("secret_key_excluded") is not True:
            raise AcceptanceFailure("backup manifest did not confirm secret key exclusion")
        entries = manifest.get("entries") or []
        return {
            "archive_bytes": len(archive),
            "entry_count": len(entries),
            "export_ms": round(elapsed, 2),
            "inspect_ms": round(inspect_elapsed, 2),
            "restore_mode": "offline",
            "content_disposition": header_value(headers, "Content-Disposition"),
        }

    run_check(checks, "healthz", health)
    run_check(checks, "readyz", readiness)
    run_check(checks, "metrics", metrics)
    run_check(checks, "authentication", authenticate)
    if client.token:
        run_check(checks, "runtime_missions", missions)
        run_check(checks, "concurrent_load", load)
        run_check(checks, "provider_smoke", provider_smoke)
        run_check(checks, "backup_export_inspect", backup_roundtrip)
        run_check(checks, "post_load_stability", health)

    failed = [check["name"] for check in checks if check["status"] != "passed"]
    report = {
        "base_url": args.base_url,
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "status": "passed" if not failed else "failed",
        "failed_checks": failed,
        "checks": checks,
    }
    rendered = json.dumps(report, ensure_ascii=False, indent=2)
    print(rendered)
    if args.output:
        path = Path(args.output)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(rendered + "\n", encoding="utf-8")
    return 0 if not failed else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except AcceptanceFailure as error:
        print(json.dumps({"status": "failed", "error": str(error)}, ensure_ascii=False), file=sys.stderr)
        sys.exit(1)
