// The hub runs at an opaque origin. Keep recovered bearer URLs in the
// trusted document and reply to the requesting button with status only.
export function installPasslinkCopy(page) {
    const cache = new Map();
    let busy = false;
    page.addEventListener("pagehide", () => cache.clear());
    page.addEventListener("popstate", () => cache.clear());
    page.addEventListener("message", async event => {
        if (event.data?.type !== "tonk-copy-passlink") return;
        const port = event.ports[0];
        if (!port) return;
        const currentHub = () => page.location.pathname === "/" &&
            event.origin === "null" &&
            page.document.querySelector('tonk-site[path="/"] > iframe')?.contentWindow === event.source;
        const { space, target } = event.data;
        let status = "failed";
        let started = false;
        try {
            if (busy || !currentHub() || !page.navigator.userActivation.isActive ||
                typeof space !== "string" || typeof target !== "string") return;
            started = busy = true;
            const path = "/api/repository/" + encodeURIComponent(space) + "/invites/" + encodeURIComponent(target) + "/copy";
            const record = async () => {
                const response = await page.fetch(path, { cache: "no-store" });
                if (!response.ok) throw new Error("Passlink unavailable");
                return response.json();
            };
            const saved = await record();
            const key = JSON.stringify([saved.account, saved.space, saved.target, saved.backup]);
            let url = cache.get(key);
            if (!url) {
                url = await page.tonkIdentity.recoverPasslink(saved);
                const active = await record();
                if (key !== JSON.stringify([active.account, active.space, active.target, active.backup])) return;
            }
            if (!currentHub()) return;
            cache.set(key, url);
            try {
                await page.navigator.clipboard.writeText(url);
                status = "copied";
            } catch {
                page.prompt("Select and copy your passlink", url);
                status = "manual";
            }
        } catch {
            // Cancellation and failed assertions leave the button available for retry.
        } finally {
            if (started) busy = false;
            port.postMessage(status);
            port.close();
        }
    });
}
