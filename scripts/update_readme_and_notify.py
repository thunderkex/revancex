import os
import sys
import re
import html
import json
import hashlib
import tempfile
import zipfile
import urllib.request
from datetime import datetime, timezone

import yaml

import ulog

README_PATH = "README.md"
RELEASES_REGISTRY_PATH = "config/releases_registry.json"
START_MARKER = "<!-- AUTO-APP-LIST-START -->"
END_MARKER = "<!-- AUTO-APP-LIST-END -->"
PATCH_SOURCES_START = "<!-- AUTO-PATCH-SOURCES-START -->"
PATCH_SOURCES_END = "<!-- AUTO-PATCH-SOURCES-END -->"
BUNDLE_BREAKDOWN_START = "<!-- AUTO-BUNDLE-BREAKDOWN-START -->"
BUNDLE_BREAKDOWN_END = "<!-- AUTO-BUNDLE-BREAKDOWN-END -->"


def _atomic_write(path, content):
    parent = os.path.dirname(os.path.abspath(path))
    os.makedirs(parent, exist_ok=True)
    fd, tmp_path = tempfile.mkstemp(prefix=".tmp_", dir=parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp_path, path)
    except BaseException:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise


def _replace_block(content, start_marker, end_marker, new_inner):
    pattern = re.compile(
        f"{re.escape(start_marker)}.*?{re.escape(end_marker)}", re.DOTALL
    )
    replacement = f"{start_marker}\n{new_inner}\n{end_marker}"
    if pattern.search(content):
        return pattern.sub(lambda _: replacement, content)
    return content


def _md_cell(s, *, strip_backticks=False):
    text = re.sub(r"[\r\n]+", " ", str(s)).strip()
    text = text.replace("|", "&#124;")
    if strip_backticks:
        text = text.replace("`", "")
    return text


def _display_app_name(app_id, apps_cfg):
    app_data = apps_cfg.get(app_id)
    if isinstance(app_data, dict):
        name = app_data.get("name") or app_data.get("display_name")
        if name:
            return name
    return app_id.replace("_", " ").title()


def _format_asset_link(info, label=None):
    if not isinstance(info, dict):
        return "-"
    url = (info.get("url") or "").strip()
    if not url or url.startswith("#"):
        return "-"
    text = label or info.get("filename") or "Download"
    return f"[{text}]({url})"


def _bundle_apps_from_cfg(apps_cfg):
    return sorted(
        k
        for k, v in apps_cfg.items()
        if isinstance(v, dict)
        and v.get("enabled", True)
        and k.lower() != "microg"
        and v.get("mode") != "install"
        and (v.get("module") or {}).get("bundle", True)
    )


def _single_module_apps_from_cfg(apps_cfg):
    return {
        k
        for k, v in apps_cfg.items()
        if isinstance(v, dict)
        and v.get("enabled", True)
        and k.lower() != "microg"
        and (v.get("module") or {}).get("single", False)
    }


def _load_modules_cfg(modules_yaml_path, apps_cfg):
    modules_cfg = {}
    if os.path.exists(modules_yaml_path):
        with open(modules_yaml_path, "r", encoding="utf-8") as f:
            y = yaml.safe_load(f)
        if y and isinstance(y.get("modules"), dict):
            for key, data in y["modules"].items():
                if not isinstance(data, dict):
                    continue
                filtered = [
                    a
                    for a in (data.get("apps") or [])
                    if isinstance(apps_cfg.get(a), dict)
                    and apps_cfg[a].get("enabled", True)
                    and (apps_cfg[a].get("module") or {}).get("bundle", True)
                ]
                modules_cfg[key] = {**data, "apps": filtered}

    if "all" not in modules_cfg:
        bundle_apps = _bundle_apps_from_cfg(apps_cfg)
        if bundle_apps:
            modules_cfg = {"all": {"apps": bundle_apps}, **modules_cfg}
    return modules_cfg


def build_patch_sources_table(sources_yaml_path):
    if not os.path.exists(sources_yaml_path):
        return None
    with open(sources_yaml_path, "r", encoding="utf-8") as f:
        y = yaml.safe_load(f)
    patch_sources = (y or {}).get("patch_sources", {})
    if not patch_sources:
        return None
    rows = [
        "| ID | Repository | Asset Pattern |",
        "| :--- | :--- | :--- |",
    ]
    for sid, sdata in patch_sources.items():
        repo = sdata.get("repo", "")
        pattern = sdata.get("asset_pattern", "")
        rows.append(f"| `{sid}` | [{repo}](https://github.com/{repo}) | `{pattern}` |")
    return "\n".join(rows)


def build_bundle_breakdown_table(modules_cfg, apps_cfg):
    if not modules_cfg:
        return None
    rows = [
        "| Bundle | Zip File | Apps | Included Applications |",
        "| :--- | :--- | :---: | :--- |",
    ]
    for key, data in sorted(modules_cfg.items()):
        apps = data.get("apps") or []
        zip_name = data.get("zip_name") or f"revancex-bundle-{key}.zip"
        bundle_name = "Core Essentials" if key == "core" else key.replace("-", " ").title()
        included = ", ".join(_display_app_name(a, apps_cfg) for a in apps)
        rows.append(f"| **{bundle_name}** | `{zip_name}` | {len(apps)} | {included} |")
    return "\n".join(rows)


def send_telegram_message(token, chat_id, message, topic_id=None):
    if not token or not chat_id:
        ulog.skip("Telegram: Bot token or chat ID missing. Skipping notification.")
        return

    if not topic_id:
        for sep in [":", "/", "#"]:
            if sep in str(chat_id):
                parts = str(chat_id).split(sep, 1)
                if parts[1].strip().isdigit():
                    chat_id = parts[0].strip()
                    topic_id = parts[1].strip()
                    break

    url = f"https://api.telegram.org/bot{token}/sendMessage"
    payload = {
        "chat_id": chat_id,
        "text": message,
        "parse_mode": "HTML",
        "disable_web_page_preview": False,
    }
    if topic_id:
        try:
            payload["message_thread_id"] = int(topic_id)
            ulog.debug(f"Telegram: Sending message to topic/thread ID: {payload['message_thread_id']}")
        except (ValueError, TypeError):
            ulog.warn(f"Telegram: Warning: Invalid topic ID: {topic_id}")

    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json", "User-Agent": "ReVanceX-Updater"},
    )
    try:
        with urllib.request.urlopen(req, timeout=15) as res:
            if res.status == 200:
                ulog.ok("Telegram: Notification sent successfully.")
            else:
                ulog.warn(f"Telegram: Failed with status {res.status}")
    except Exception as e:
        ulog.warn(f"Telegram: Error sending message: {e}")


def main():
    repo_slug = os.environ.get("GITHUB_REPOSITORY", "")
    run_number = os.environ.get("GITHUB_RUN_NUMBER", "0")
    tag_name = os.environ.get("RELEASE_TAG", f"auto-{run_number}")
    output_dir = os.environ.get("OUTPUT_DIR", "output")
    telegram_token = os.environ.get("TG_TOKEN", "")
    telegram_chat_id = os.environ.get("TG_CHAT", "")
    telegram_channel_id = os.environ.get("TG_CHANNEL", "")
    telegram_topic_id = os.environ.get("TG_TOPIC", "")

    os.makedirs("tmp", exist_ok=True)
    registry = {
        "stock_apps": {},
        "single_modules": {},
        "bundles": {},
        "standalone_modules": {},
        "custom_bundles": {},
    }
    if os.path.exists(RELEASES_REGISTRY_PATH):
        try:
            with open(RELEASES_REGISTRY_PATH, "r", encoding="utf-8") as f:
                loaded = json.load(f)
        except json.JSONDecodeError as e:
            ulog.fail(f"{RELEASES_REGISTRY_PATH}: Corrupt JSON: {e}")
            sys.exit(1)
        if not isinstance(loaded, dict):
            ulog.fail(f"{RELEASES_REGISTRY_PATH}: Top-level JSON must be an object")
            sys.exit(1)
        for key, val in loaded.items():
            if key != "root_apps":
                registry[key] = val
    if not isinstance(registry.get("standalone_modules"), dict):
        registry["standalone_modules"] = {}

    apps_yaml_path = os.path.join(os.path.dirname(__file__), "..", "config", "apps.yaml")
    if not os.path.exists(apps_yaml_path):
        ulog.fail(f"{apps_yaml_path}: Missing apps.yaml")
        sys.exit(1)
    with open(apps_yaml_path, "r", encoding="utf-8") as f:
        apps_doc = yaml.safe_load(f)
    if not isinstance(apps_doc, dict) or not isinstance(apps_doc.get("apps"), dict):
        ulog.fail(f"{apps_yaml_path}: Invalid apps.yaml structure")
        sys.exit(1)
    apps_cfg = apps_doc["apps"]

    def _resolve_app_key(filename, is_module=False):
        stem = filename[:-4]
        if is_module:
            clean = (
                stem.replace("revancex-module-", "")
                .replace("revanced-module-", "")
                .replace("-module", "")
                .replace("revancex-", "")
                .replace("revanced-", "")
            )
        else:
            clean = stem.replace("-patched", "")
        if clean in apps_cfg:
            return clean
        for app_id, app_data in apps_cfg.items():
            if not isinstance(app_data, dict):
                continue
            app_name = app_data.get("name") or app_data.get("display_name") or app_id.replace("_", " ").title()
            sanitized = re.sub(r"[^a-zA-Z0-9]+", "-", app_name).strip("-")
            if clean == app_id or clean == sanitized or clean.lower() == app_id.lower():
                return app_id

        candidates = []
        for app_id, app_data in apps_cfg.items():
            if not isinstance(app_data, dict):
                continue
            app_name = app_data.get("name") or app_data.get("display_name") or app_id.replace("_", " ").title()
            sanitized = re.sub(r"[^a-zA-Z0-9]+", "-", app_name).strip("-")
            for prefix in [f"{sanitized}-", f"{app_id}-"]:
                if stem.startswith(prefix) or clean.startswith(prefix):
                    candidates.append((len(prefix), app_id))
        if candidates:
            candidates.sort(key=lambda c: c[0], reverse=True)
            return candidates[0][1]
        m = re.match(r"^([a-zA-Z0-9_\s]+?)-v?\d", clean)
        if m:
            prefix = m.group(1).strip("-")
            prefix_lower = prefix.lower().replace("-", "_").replace(" ", "_")
            if prefix_lower in apps_cfg:
                return prefix_lower
            return prefix_lower
        return clean.lower()

    now_iso = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    new_files = sorted(os.listdir(output_dir)) if os.path.exists(output_dir) else []

    build_report = {}
    build_report_path = os.path.join(output_dir, "BUILD_REPORT.json")
    if os.path.exists(build_report_path):
        with open(build_report_path, "r", encoding="utf-8") as f:
            build_report = json.load(f)

    test_report = {}
    test_report_path = os.path.join(output_dir, "TEST_REPORT.json")
    if os.path.exists(test_report_path):
        with open(test_report_path, "r", encoding="utf-8") as f:
            test_report = json.load(f)

    test_by_app = {
        it.get("app"): it for it in (test_report.get("items") or []) if isinstance(it, dict) and it.get("app")
    }
    report_apps = build_report.get("apps", {}) if isinstance(build_report, dict) else {}

    def _file_sha256_and_size(path):
        h = hashlib.sha256()
        size = 0
        with open(path, "rb") as fp:
            while True:
                chunk = fp.read(65536)
                if not chunk:
                    break
                h.update(chunk)
                size += len(chunk)
        return h.hexdigest(), size

    def _apk_archs(path):
        found = set()
        has_native = False
        try:
            with zipfile.ZipFile(path, "r") as zf:
                for n in zf.namelist():
                    if n.startswith("lib/") and n.endswith(".so"):
                        has_native = True
                        parts = n.split("/")
                        if len(parts) >= 2 and parts[1] in ("arm64-v8a", "armeabi-v7a", "x86_64"):
                            found.add(parts[1])
        except Exception:
            return None
        if not has_native:
            return ["all"]
        return [a for a in ("arm64-v8a", "armeabi-v7a", "x86_64") if a in found] or None

    def _validation_for_app(app_key):
        ti = test_by_app.get(app_key)
        rep = report_apps.get(app_key, {}) if isinstance(report_apps, dict) else {}
        if ti:
            st = ti.get("status")
            if st == "passed":
                if rep.get("status") in ("degraded", "success_unpatched") or rep.get("warnings"):
                    return "warning"
                return "passed"
            if st == "failed":
                return "failed"
            return "unknown"
        if rep:
            if rep.get("validation_status"):
                return rep["validation_status"]
            st = rep.get("status")
            if st == "success":
                return "passed"
            if st in ("degraded", "success_unpatched"):
                return "warning"
            if st == "failed":
                return "failed"
        return "unknown"

    def _read_module_prop(zf):
        props = {}
        if "module.prop" in zf.namelist():
            with zf.open("module.prop") as f:
                raw = f.read(65536)
            prop_text = raw.decode("utf-8", errors="replace")
            for line in prop_text.splitlines():
                stripped = line.strip()
                if not stripped or stripped.startswith("#") or "=" not in stripped:
                    continue
                k, v = stripped.split("=", 1)
                props[k.strip()] = v.strip()
        return props

    def _inspect_zip_payload(zip_path):
        items = []
        version_code = None
        try:
            with zipfile.ZipFile(zip_path, "r") as zf:
                props = _read_module_prop(zf)
                raw_vc = props.get("versionCode", "")
                if raw_vc.isdigit():
                    version_code = int(raw_vc)
                for n in sorted(zf.namelist()):
                    if n.startswith("apks/") and n.endswith(".apk"):
                        stem = os.path.basename(n)[:-4]
                        app_id = _resolve_app_key(stem + ".apk", is_module=False)
                        pkg = apps_cfg.get(app_id, {}).get("package", "") if isinstance(apps_cfg.get(app_id), dict) else ""
                        rep = report_apps.get(app_id, {}) if isinstance(report_apps, dict) else {}
                        ver = rep.get("resolved_version") or rep.get("fetched_version")
                        items.append({"app": app_id, "package": pkg, "version": ver, "path": n})
        except Exception:
            return None, None
        return items, version_code

    def _inspect_standalone_module_zip(zip_path):
        props = {}
        payload = []
        version_code = None
        try:
            with zipfile.ZipFile(zip_path, "r") as zf:
                names = zf.namelist()
                props = _read_module_prop(zf)
                raw_vc = props.get("versionCode", "")
                if raw_vc.isdigit():
                    version_code = int(raw_vc)
                if "apks.list" in names:
                    with zf.open("apks.list") as f:
                        raw = f.read(262144)
                    list_text = raw.decode("utf-8", errors="replace")
                    for raw_line in list_text.splitlines():
                        line = raw_line.strip()
                        if not line or line.startswith("#"):
                            continue
                        if ":" in line:
                            app_name, pkg = line.split(":", 1)
                        else:
                            app_name, pkg = line, ""
                        app_name = app_name.strip()
                        pkg = pkg.strip()
                        if not app_name:
                            continue
                        payload.append({
                            "app": app_name,
                            "package": pkg,
                            "path": f"apks/{app_name}.apk",
                        })
                if not payload:
                    for n in sorted(names):
                        if n.startswith("apks/") and n.endswith(".apk"):
                            app_name = os.path.basename(n)[:-4]
                            payload.append({
                                "app": app_name,
                                "package": "",
                                "path": n,
                            })
        except Exception:
            return {}, None, None
        return props, payload, version_code

    def _extract_arch_token(*texts):
        for text in texts:
            if not text:
                continue
            m = re.search(r"(?<![a-z0-9])(arm64|universal)(?![a-z0-9])", str(text), re.I)
            if m:
                return m.group(1).lower()
        return None

    def _standalone_module_key(module_id, arch):
        sanitized = re.sub(r"[^a-zA-Z0-9_]+", "_", str(module_id or "")).strip("_").lower()
        if not sanitized:
            sanitized = "standalone_module"
        if arch and not sanitized.endswith(f"_{arch}"):
            return f"{sanitized}_{arch}"
        return sanitized

    for fname in new_files:
        fpath = os.path.join(output_dir, fname)
        if not os.path.isfile(fpath):
            continue

        url = f"https://github.com/{repo_slug}/releases/download/{tag_name}/{fname}" if repo_slug else ""
        sha256, size_bytes = _file_sha256_and_size(fpath)

        if fname.endswith(".apk") and not fname.endswith(".idsig"):
            if "-root" in fname:
                continue
            app_key = _resolve_app_key(fname, is_module=False)
            rep = report_apps.get(app_key, {}) if isinstance(report_apps, dict) else {}
            archs = _apk_archs(fpath) or rep.get("supported_archs")
            opt_mode = rep.get("optimization_mode") or (
                "lite" if (apps_cfg.get(app_key, {}) or {}).get("mode") == "lite" else "full"
            )
            entry = {
                "filename": fname,
                "url": url,
                "tag": tag_name,
                "updated_at": now_iso,
                "sha256": sha256,
                "size_bytes": size_bytes,
                "optimization_mode": opt_mode,
                "validation_status": _validation_for_app(app_key),
            }
            if rep.get("resolved_version"):
                entry["version"] = rep["resolved_version"]
            if archs:
                entry["supported_archs"] = archs
            registry["stock_apps"][app_key] = entry
        elif fname.endswith(".zip"):
            module_prop, standalone_payload, standalone_vc = _inspect_standalone_module_zip(fpath)
            env_vc = os.environ.get("VERSION_CODE", "").strip()
            is_standalone = (
                tag_name.startswith("mixplorer-")
                or fname.lower().endswith("-ksu.zip")
                or module_prop.get("id") == "mixplorer_suite"
            )
            if "custom" in fname or "custom" in tag_name:
                payload, zip_vc = _inspect_zip_payload(fpath)
                resolved_vc = zip_vc or (int(env_vc) if env_vc.isdigit() else None)
                entry = {
                    "filename": fname,
                    "url": url,
                    "tag": tag_name,
                    "updated_at": now_iso,
                    "sha256": sha256,
                    "size_bytes": size_bytes,
                }
                if resolved_vc is not None:
                    entry["version_code"] = resolved_vc
                if payload is not None:
                    entry["payload"] = payload
                registry["custom_bundles"][fname] = entry
            elif "bundle" in fname:
                payload, zip_vc = _inspect_zip_payload(fpath)
                resolved_vc = zip_vc or (int(env_vc) if env_vc.isdigit() else None)
                entry = {
                    "filename": fname,
                    "url": url,
                    "tag": tag_name,
                    "updated_at": now_iso,
                    "sha256": sha256,
                    "size_bytes": size_bytes,
                }
                if resolved_vc is not None:
                    entry["version_code"] = resolved_vc
                if payload is not None:
                    entry["payload"] = payload
                registry["bundles"][fname] = entry
            elif is_standalone:
                resolved_vc = standalone_vc or (int(env_vc) if env_vc.isdigit() else None)
                module_id = module_prop.get("id") or (
                    "mixplorer_suite"
                    if (tag_name.startswith("mixplorer-") or "mixplorer" in fname.lower())
                    else re.sub(r"[^a-zA-Z0-9_]+", "_", fname[:-4]).strip("_").lower()
                )
                arch = _extract_arch_token(fname, module_prop.get("name", ""))
                reg_key = _standalone_module_key(module_id, arch)
                raw_ver = (module_prop.get("version") or "").strip()
                if not raw_ver:
                    for candidate in (fname, tag_name):
                        vm = re.search(r"v(\d+(?:\.\d+)+)", candidate, re.I)
                        if vm:
                            raw_ver = vm.group(1)
                            break
                clean_ver = raw_ver.lstrip("vV") if raw_ver else ""
                mod_name = (module_prop.get("name") or "").strip() or fname[:-4]
                entry = {
                    "module_id": module_id,
                    "name": mod_name,
                    "version": clean_ver,
                    "filename": fname,
                    "url": url,
                    "tag": tag_name,
                    "updated_at": now_iso,
                    "sha256": sha256,
                    "size_bytes": size_bytes,
                }
                if resolved_vc is not None:
                    entry["version_code"] = resolved_vc
                if arch:
                    entry["arch"] = arch
                if standalone_payload is not None:
                    entry["payload"] = standalone_payload
                registry["standalone_modules"][reg_key] = entry
            else:
                payload, zip_vc = _inspect_zip_payload(fpath)
                resolved_vc = zip_vc or (int(env_vc) if env_vc.isdigit() else None)
                app_key = _resolve_app_key(fname, is_module=True)
                rep = report_apps.get(app_key, {}) if isinstance(report_apps, dict) else {}
                entry = {
                    "filename": fname,
                    "url": url,
                    "tag": tag_name,
                    "updated_at": now_iso,
                    "sha256": sha256,
                    "size_bytes": size_bytes,
                    "optimization_mode": rep.get("optimization_mode") or "full",
                    "validation_status": _validation_for_app(app_key),
                }
                if resolved_vc is not None:
                    entry["version_code"] = resolved_vc
                if rep.get("resolved_version"):
                    entry["version"] = rep["resolved_version"]
                if rep.get("supported_archs"):
                    entry["supported_archs"] = rep["supported_archs"]
                registry["single_modules"][app_key] = entry

    if tag_name.startswith("auto-v"):
        total_t = (test_report.get("passed", 0) + test_report.get("failed", 0) + test_report.get("skipped", 0)) if test_report else 0
        if total_t > 0:
            pass_rate = round(test_report["passed"] / total_t, 4)
        else:
            summ = build_report.get("summary", {}) if isinstance(build_report, dict) else {}
            tot_b = summ.get("total", 0)
            pass_rate = round((summ.get("success", 0) + summ.get("degraded", 0)) / tot_b, 4) if tot_b > 0 else None
        registry["build_health"] = {
            "release_tag": tag_name,
            "cli_version": build_report.get("revancex_version") or "1.1.0",
            "built_at": now_iso,
            "pass_rate": pass_rate,
            "active_sources": [],
        }

    # Prune stock_apps and single_modules against apps.yaml on every run, and drop dead #anchor placeholders.
    active_apps = {
        k for k, v in apps_cfg.items() if isinstance(v, dict) and v.get("enabled", True)
    }
    registry["stock_apps"] = {
        k: v
        for k, v in (registry.get("stock_apps") or {}).items()
        if k in active_apps
        and isinstance(v, dict)
        and not (str(v.get("url", "")).startswith("#") and v.get("tag") == "auto-0")
    }
    valid_single_modules = _single_module_apps_from_cfg(apps_cfg)
    registry["single_modules"] = {
        k: v
        for k, v in (registry.get("single_modules") or {}).items()
        if k in valid_single_modules
        and isinstance(v, dict)
        and not (str(v.get("url", "")).startswith("#") and v.get("tag") == "auto-0")
    }

    modules_yaml_path = os.path.join(os.path.dirname(__file__), "..", "config", "modules.yaml")
    modules_cfg = _load_modules_cfg(modules_yaml_path, apps_cfg)

    _atomic_write(RELEASES_REGISTRY_PATH, json.dumps(registry, indent=2, sort_keys=True) + "\n")

    app_names = sorted(
        active_apps | set(registry["stock_apps"].keys()) | set(registry["single_modules"].keys())
    )

    stock_module_table = [
        "| App | Patched APK | Single Root Module | Last Updated |",
        "| :--- | :--- | :--- | :--- |",
    ]
    for app in app_names:
        stock_info = registry["stock_apps"].get(app)
        module_info = registry["single_modules"].get(app)
        clean_name = _display_app_name(app, apps_cfg)

        stock_str = _format_asset_link(stock_info)
        module_str = _format_asset_link(module_info)

        timestamps = [
            info["updated_at"]
            for info in (stock_info, module_info)
            if isinstance(info, dict) and info.get("updated_at")
        ]
        date_str = max(timestamps) if timestamps else "-"

        stock_module_table.append(f"| **{clean_name}** | {stock_str} | {module_str} | {date_str} |")
    if len(stock_module_table) == 2:
        stock_module_table.append("| _None yet_ | - | - | - |")

    bundle_table = [
        "| Bundle Name | Included Apps & Payload Files | Download Link | Release Tag | Updated At |",
        "| :--- | :--- | :--- | :--- | :--- |",
    ]
    for bname, bdata in sorted(registry["bundles"].items()):
        mod_key = "core" if bname == "revancex-bundle.zip" else bname.replace("revancex-bundle-", "").replace(".zip", "")
        mod_info = modules_cfg.get(mod_key)
        if mod_info and "apps" in mod_info:
            apps = mod_info["apps"]
            clean_bname = "Core Essentials Bundle" if mod_key == "core" else f"{mod_key.replace('-', ' ').title()} Bundle"
            list_items = "".join(
                f"<li><b>{_display_app_name(app, apps_cfg)}</b>: <code>apks/{app}.apk</code></li>"
                for app in apps
            )
            included = f"<details><summary><b>{len(apps)} Apps / APKs (Click to view)</b></summary><ul>{list_items}</ul></details>"
        else:
            clean_bname = bname.replace("revancex-bundle-", "").replace(".zip", "").replace("-", " ").title() + " Bundle"
            included = "Configured apps"
        dl_link = _format_asset_link(bdata, label="Download Zip")
        bundle_table.append(
            f"| **{clean_bname}**<br><code>{bname}</code> | {included} | {dl_link} | `{bdata['tag']}` | {bdata.get('updated_at', '')} |"
        )
    if len(bundle_table) == 2:
        bundle_table.append("| _None yet_ | - | - | - | - |")

    standalone_table = [
        "| Module | Included Apps & Payload Files | Download Link | Release Tag | Updated At |",
        "| :--- | :--- | :--- | :--- | :--- |",
    ]
    for skey, sdata in sorted((registry.get("standalone_modules") or {}).items()):
        if not isinstance(sdata, dict):
            continue
        raw_name = str(sdata.get("name") or skey)
        mod_name = _md_cell(html.escape(raw_name))
        mod_ver = str(sdata.get("version") or "").strip()
        ver_suffix = (
            f" v{_md_cell(html.escape(mod_ver))}"
            if mod_ver and f"v{mod_ver}" not in raw_name
            else ""
        )
        fname_esc = _md_cell(html.escape(str(sdata.get("filename") or skey)))
        payload_items = sdata.get("payload") or []
        if payload_items:
            list_items = []
            for item in payload_items:
                if not isinstance(item, dict):
                    continue
                app_label = _md_cell(html.escape(str(item.get("app") or "")))
                pkg_label = _md_cell(html.escape(str(item.get("package") or "")))
                path_label = _md_cell(
                    html.escape(
                        str(item.get("path") or f"apks/{item.get('app', '')}.apk")
                    )
                )
                if pkg_label:
                    list_items.append(
                        f"<li><b>{app_label}</b> (<code>{pkg_label}</code>): <code>{path_label}</code></li>"
                    )
                else:
                    list_items.append(
                        f"<li><b>{app_label}</b>: <code>{path_label}</code></li>"
                    )
            included = (
                f"<details><summary><b>{len(list_items)} Apps / APKs (Click to view)</b></summary>"
                f"<ul>{''.join(list_items)}</ul></details>"
            )
        else:
            included = "-"
        dl_link = _md_cell(_format_asset_link(sdata, label="Download Zip"))
        tag_str = _md_cell(sdata.get("tag") or "", strip_backticks=True)
        tag_cell = f"`{tag_str}`" if tag_str else "-"
        updated_str = _md_cell(html.escape(str(sdata.get("updated_at") or "-")))
        standalone_table.append(
            f"| **{mod_name}{ver_suffix}**<br><code>{fname_esc}</code> | {included} | {dl_link} | {tag_cell} | {updated_str} |"
        )
    if len(standalone_table) == 2:
        standalone_table.append("| _None yet_ | - | - | - | - |")

    custom_table = [
        "| Custom Bundle | Download Link | Release Tag | Updated At |",
        "| :--- | :--- | :--- | :--- |",
    ]
    for cname, cdata in sorted(registry["custom_bundles"].items()):
        dl_link = _format_asset_link(cdata, label="Download Zip")
        custom_table.append(
            f"| **{cname}** | {dl_link} | `{cdata['tag']}` | {cdata.get('updated_at', '')} |"
        )
    if len(custom_table) == 2:
        custom_table.append("| _None yet_ | - | - | - |")

    content_parts = [
        START_MARKER,
        "### Patched Apps & Single Root Modules",
        "\n".join(stock_module_table),
        "",
        "### Bundle Modules (Multi-App)",
        "\n".join(bundle_table),
        "",
        "### Standalone Modules (KernelSU / Magisk)",
        "\n".join(standalone_table),
        "",
        "### Custom Bundle Modules",
        "\n".join(custom_table),
        END_MARKER,
    ]
    replacement_text = "\n\n".join(content_parts)

    readme_content = ""
    if os.path.exists(README_PATH):
        with open(README_PATH, "r", encoding="utf-8") as f:
            readme_content = f.read()

    if START_MARKER in readme_content and END_MARKER in readme_content:
        pattern = re.compile(f"{re.escape(START_MARKER)}.*?{re.escape(END_MARKER)}", re.DOTALL)
        updated_readme = pattern.sub(lambda _: replacement_text, readme_content)
    else:
        updated_readme = readme_content.rstrip() + "\n\n" + replacement_text + "\n"

    sources_yaml_path = os.path.join(os.path.dirname(__file__), "..", "config", "sources.yaml")
    patch_sources_table = build_patch_sources_table(sources_yaml_path)
    if patch_sources_table:
        updated_readme = _replace_block(
            updated_readme, PATCH_SOURCES_START, PATCH_SOURCES_END, patch_sources_table
        )
        ulog.ok("README: Patch sources block updated from sources.yaml.")

    bundle_breakdown_table = build_bundle_breakdown_table(modules_cfg, apps_cfg)
    if bundle_breakdown_table:
        updated_readme = _replace_block(
            updated_readme, BUNDLE_BREAKDOWN_START, BUNDLE_BREAKDOWN_END, bundle_breakdown_table
        )
        ulog.ok("README: Bundle breakdown block updated from modules.yaml.")

    _atomic_write(README_PATH, updated_readme)
    ulog.ok("README: Updated successfully with persistent releases registry.")

    built_assets = [
        f
        for f in new_files
        if os.path.isfile(os.path.join(output_dir, f))
        and (f.endswith(".apk") or f.endswith(".zip"))
        and not f.endswith(".idsig")
        and not f.endswith(".md")
    ]
    if built_assets:
        built_list_str = "\n".join([f"• <code>{html.escape(f)}</code>" for f in built_assets])
        safe_tag = html.escape(str(tag_name))
        safe_run = html.escape(str(run_number))
        tg_text = (
            f"🚀 <b>ReVanceX Build Finished!</b>\n\n"
            f"<b>Tag:</b> <code>{safe_tag}</code>\n"
            f"<b>Run:</b> #{safe_run}\n"
            f"<b>Time:</b> {now_iso}\n\n"
            f"<b>Built Assets:</b>\n{built_list_str}\n\n"
            f"🔗 <a href='https://github.com/{html.escape(repo_slug)}/releases/tag/{safe_tag}'>View GitHub Release</a>"
        )
        targets = []
        if telegram_chat_id:
            targets.append((telegram_chat_id, telegram_topic_id))
        if telegram_channel_id and telegram_channel_id != telegram_chat_id:
            targets.append((telegram_channel_id, None))

        if not targets or not telegram_token:
            ulog.skip("Telegram: Bot token or chat/channel ID missing. Skipping notification.")
        else:
            for target_chat_id, target_topic_id in targets:
                send_telegram_message(telegram_token, target_chat_id, tg_text, topic_id=target_topic_id)


if __name__ == "__main__":
    main()
