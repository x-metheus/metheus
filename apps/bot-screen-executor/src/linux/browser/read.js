// Run only in Chromium's isolated world. Anonymous text must come from a
// fresh credential-free response, never from the possibly signed-in DOM.
async function read(url, identity) {
    if (!identity?.probe) self.metheusSelection = null;
    const human = {effect: 'human'};
    const challenge = (root, text) => root.querySelector('input[type=password],input[autocomplete=one-time-code],iframe[src*=captcha i]') ||
        /captcha|verify you are human|人机验证|验证码/i.test(text) ||
        (!text.trim() && root.querySelector('canvas,video,img:not([alt]),iframe'));
    const blocked = () => location.href !== url || challenge(document, document.body.innerText) ||
        document.querySelector(':modal') || Array.from(document.querySelectorAll('[aria-modal=true i]')).some(n => n.checkVisibility({visibilityProperty:true}));
    const controller = self.metheusAbort = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(3200)]);
    async function fetchText(resource, credentials, guest = false) {
        if (navigator.serviceWorker?.controller) throw Error();
        const response = await fetch(resource, {mode:'same-origin', credentials, referrerPolicy:'no-referrer',
            cache:'no-store', redirect:guest ? 'manual' : 'error', signal});
        if (guest && (response.type === 'opaqueredirect' || [401,403].includes(response.status))) return null;
        const type = response.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
        if (!response.ok || response.url !== resource || !['text/html','text/plain'].includes(type)) throw Error();
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        let source = '', size = 0;
        while (true) {
            const {done, value} = await reader.read();
            if (done) break;
            if ((size += value.length) > 1048576) throw Error();
            source += decoder.decode(value, {stream:true});
        }
        source += decoder.decode();
        if (navigator.serviceWorker?.controller) throw Error();
        const template = document.createElement('template');
        if (type === 'text/html') template.innerHTML = source;
        return {type, source, root:template.content};
    }
    const markers = root => Array.from(root.querySelectorAll(
        'meta[name="user-login"],meta[name="current-user"],[data-current-user],#account-email,#current-user'
    ), n => (n.localName === 'meta' ? n.content : n.getAttribute('data-current-user') ?? n.textContent).trim());
    async function identify() {
        const {endpoint, account, unchanged} = identity;
        const matches = root => markers(root).length > 0 && markers(root).every(id => id === account);
        const guest = await fetchText(endpoint, 'omit', true);
        if (guest && (guest.source.trim() === account || markers(guest.root).some(Boolean))) return false;
        const live = await fetchText(endpoint, 'same-origin');
        if (live.type === 'text/plain') {
            return live.source.trim() === account && (markers(document).length ? matches(document) : unchanged);
        }
        for (const n of live.root.querySelectorAll('script,style,template')) n.remove();
        return matches(live.root) && !challenge(live.root, live.root.textContent) && matches(document);
    }
    try {
        if (blocked()) return human;
        if (identity) {
            if (!await identify()) return {effect:'identity_changed'};
            if (blocked()) return human;
            if (identity.probe) return true;
            const text = document.body.innerText.slice(0,8000).toWellFormed();
            const nodes = Array.from(document.querySelectorAll('input,textarea,button,a[href],select'))
                .filter(n => !n.matches(':disabled') && n.type !== 'hidden' && !n.closest('[inert],[aria-disabled=true]') &&
                    n.checkVisibility({visibilityProperty:true, opacityProperty:true})).slice(0,64);
            const elements = nodes.map((n,i) => ({
                element:identity.handles[i], kind:(n.type || n.localName).slice(0,16).toWellFormed(),
                label:(n.getAttribute('aria-label') || n.labels?.[0]?.innerText || n.innerText || n.placeholder || n.name || n.id || '').slice(0,120).toWellFormed()
            }));
            const selection = new Map(nodes.map((n,i) => [identity.handles[i], {node:n, html:n.outerHTML, href:n.href}]));
            if (!await identify()) return {effect:'identity_changed'};
            if (blocked()) return human;
            self.metheusSelection = {selection, blocked, available:n => n.isConnected && !n.matches(':disabled') &&
                !n.closest('[inert],[aria-disabled=true]') && n.checkVisibility({visibilityProperty:true, opacityProperty:true})};
            return {text, elements};
        }
        const resource = new URL(url);
        resource.hash = '';
        let {type, source, root} = await fetchText(resource.href, 'omit');
        if (blocked()) return human;
        if (type === 'text/html') {
            for (const n of root.querySelectorAll('script,style,title,template,noscript,[hidden],textarea,select')) n.remove();
            for (const n of root.querySelectorAll('p,div,li,br,h1,h2,h3,tr,button')) n.after('\n');
            source = root.textContent;
        }
        if (!source.trim() || challenge(root, source)) return human;
        return {text:source.trim().slice(0,8000).toWellFormed(), elements:[]};
    } catch { return identity ? {effect:'identity_changed'} : human; }
    finally { controller.abort(); self.metheusAbort = null; }
}
