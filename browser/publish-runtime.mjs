// A running MV3 worker can retain the previous JS module graph while fetching
// WASM from disk for the first time. Publish each graph under immutable URLs.
import {createHash} from "node:crypto"
import {readdir, readFile, mkdir, rename, writeFile, rm, stat} from "node:fs/promises"
import {join, resolve} from "node:path"
import {pathToFileURL} from "node:url"

async function fingerprint(dir) {
  const hash = createHash("sha256")
  async function visit(relative) {
    for (const name of (await readdir(join(dir, relative))).sort()) {
      const file = join(relative, name)
      const path = join(dir, file)
      if ((await stat(path)).isDirectory()) await visit(file)
      else hash.update(file).update("\0").update(createHash("sha256").update(await readFile(path)).digest())
    }
  }
  await visit("")
  return hash.digest("hex")
}

export async function publishRuntime(stage, out) {
  // Run the generated import table against the exact bytes we're publishing.
  const bindings = await import(pathToFileURL(join(stage, "worker.js")))
  await bindings.default({module_or_path: await readFile(join(stage, "worker_bg.wasm"))})
  const build = await fingerprint(stage)
  await mkdir(out, {recursive:true})
  const dest = join(out, build)
  try {
    await rename(stage, dest)
  } catch (error) {
    if (!["EEXIST","ENOTEMPTY"].includes(error.code) || await fingerprint(dest) !== build) throw error
  }

  // The entry point changes only once all of the new files are in place.
  const entry = join(out, "index.js")
  const previous = await readFile(entry, "utf8").catch(error => {
    if (error.code !== "ENOENT") throw error
    return ""
  })
  const prior = previous.match(/build = "([a-f0-9]{64})"/)?.[1]
  const temp = entry + "." + process.pid
  await writeFile(temp, 'export const build = "' + build + '"\n' +
    'export {default, activate, searchPassages} from "./' + build + '/worker.js"\n')
  await rename(temp, entry)

  // Keep one previous generation for workers that have not yet reloaded.
  if (prior && prior !== build) {
    for (const name of await readdir(out)) {
      if (/^[a-f0-9]{64}$/.test(name) && name !== build && name !== prior)
        await rm(join(out, name), {recursive:true,force:true})
    }
  }
  return build
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  console.log("Trails runtime", await publishRuntime(resolve(process.argv[2]), resolve(process.argv[3])))
}
