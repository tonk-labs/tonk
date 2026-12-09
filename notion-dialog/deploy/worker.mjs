// A pull request's notion-dialog preview: one container running the server,
// behind this Worker. The container's disk is its only store, so the
// workspace starts over whenever the container does (a new deploy, or after
// it sleeps).
import { Container } from '@cloudflare/containers';

export class NotionDialog extends Container {
  defaultPort = 8080;
  sleepAfter = '2h';
  enableInternet = false;

  async fetch(request) {
    // The server checks each request's Origin against the address members
    // use, and builds links from it: the Worker's own origin.
    this.envVars = {
      PUBLIC_URL: new URL(request.url).origin,
      NOTION_DIALOG_SIGN_IN_CODE: this.env.SIGN_IN_CODE ?? '',
    };
    return super.fetch(request);
  }
}

export default {
  async fetch(request, env) {
    if (!env.SIGN_IN_CODE) {
      return new Response('This preview has no sign-in code.', { status: 503 });
    }
    return env.NOTION_DIALOG.getByName('preview').fetch(request);
  },
};
