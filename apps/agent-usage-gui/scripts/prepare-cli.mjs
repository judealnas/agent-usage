import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join } from "node:path";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const run = (args) => execFileSync("cargo", args, { cwd: root, encoding: "utf8" });
const target = process.env.TAURI_ENV_TARGET_TRIPLE || execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (.+)$/m)[1].trim();
const metadata = JSON.parse(run(["metadata", "--no-deps", "--format-version", "1", "--locked"]));
const sidecars = ["agent-usage-cli", "agent-usage-mcp"];
execFileSync("cargo", ["build", ...sidecars.flatMap(name => ["-p", name]), "--release", "--locked", "--target", target], { cwd: root, stdio: "inherit" });
const suffix = target.includes("windows") ? ".exe" : "";
const destination = fileURLToPath(new URL("../src-tauri/binaries/", import.meta.url));
mkdirSync(destination, { recursive: true });
for (const name of sidecars) {
  copyFileSync(join(metadata.target_directory, target, "release", `${name}${suffix}`), join(destination, `${name}-${target}${suffix}`));
}
