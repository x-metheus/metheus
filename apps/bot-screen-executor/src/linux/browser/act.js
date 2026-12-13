// The page never supplies code or selectors. Consume the inspected nodes before
// dispatching events, since page handlers may synchronously change the DOM.
function act(element, op, value) {
    const state = self.metheusSelection;
    self.metheusSelection = null;
    const selected = state?.selection.get(element);
    if (!selected) return {effect:'stale'};
    if (state.blocked()) return {effect:'human'};
    const n = selected.node;
    const unchanged = () => state.available(n) && n.outerHTML === selected.html && n.href === selected.href;
    if (!unchanged()) return {effect:'stale'};
    if (op === 'click') {
        if (n.type === 'file' || (n.localName === 'a' && !['http:', 'https:'].includes(n.protocol))) return {effect:'stale'};
        n.click();
        return {effect:'uncertain'};
    }
    if (op === 'download') {
        if (n.localName !== 'a' || n.origin !== location.origin) return {effect:'stale'};
        self.metheusDownload = () => {
            self.metheusDownload = null;
            if (state.blocked() || !unchanged()) return false;
            n.click();
            return true;
        };
        return {href:n.href};
    }
    if (op === 'fill' && ['text','email','search','tel','url','number','textarea'].includes(n.type) && !n.readOnly) {
        n.value = value;
        self.metheusVerify = () => !state.blocked() && state.available(n) && n.value === value;
    } else if (op === 'upload' && n.type === 'file') {
        const transfer = new DataTransfer();
        const file = new File([Uint8Array.from(atob(value.data), c => c.charCodeAt(0))], value.name);
        transfer.items.add(file);
        n.files = transfer.files;
        self.metheusVerify = () => !state.blocked() && state.available(n) && n.files[0] === file;
    } else return {effect:'stale'};
    n.dispatchEvent(new Event('input', {bubbles:true}));
    n.dispatchEvent(new Event('change', {bubbles:true}));
    return 'pending';
}
