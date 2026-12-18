(() => {
  if (window.RoomNative) return;
  const saved = 'castcorder.picker.demo-room';
  const guest = 'b'.repeat(64);
  const host = 'a'.repeat(64);
  const invite = 'desktop-preview-invite';
  let room;
  let take;

  function snapshot() {
    return { ok: true, ...room, hostId: host, roomId: 'desktop-preview', signals: [], take };
  }

  window.RoomNative = {
    call(input) {
      const request = JSON.parse(input);
      switch (request.op) {
        case 'host':
        case 'join':
          room = {
            id: request.op === 'host' ? host : guest,
            online: request.op === 'join' || Boolean(request.online),
            invite,
            peers: request.op === 'host' ? [] : [{ id: host, name: 'Demo host' }],
          };
          sessionStorage.setItem(saved, request.op);
          return snapshot();
        case 'poll':
        case 'signal':
          return snapshot();
        case 'take':
          take = { id: 'desktop-demo-take', state: request.state === 'start' ? 'recording' : 'idle' };
          return snapshot();
        case 'media_status':
          return { ok: true, transport: 'wireguard', relay: false, peers: [] };
        case 'leave':
          sessionStorage.removeItem(saved);
          room = undefined;
          return { ok: true };
        default:
          return { ok: false, error: 'The desktop preview uses a simulated room.' };
      }
    },
  };

  window.addEventListener('DOMContentLoaded', () => {
    const operation = sessionStorage.getItem(saved);
    if (operation === 'host') document.getElementById('host-room')?.click();
    if (operation === 'join') {
      const input = document.getElementById('invite-code');
      if (input) input.value = invite;
      document.getElementById('join-room')?.click();
    }
  });
})();
