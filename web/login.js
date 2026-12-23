// Says why someone who was signed in is here again.
document.getElementById('ended').hidden = !new URLSearchParams(location.search).has('ended');
