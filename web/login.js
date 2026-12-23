// Says why someone who was signed in is here again.
const why = new URLSearchParams(location.search);
for (const id of ['ended', 'unsaved']) document.getElementById(id).hidden = !why.has(id);
