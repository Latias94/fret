import {PlayerView, bindPreferences, params, readAsset, routeMode, showError} from '../../assets/player.js';

const status = document.querySelector('#player-status');
const photo = document.querySelector('#gallery-fallback');
const stories = [...document.querySelectorAll('[data-story]')];

async function main() {
  if (!routeMode('gallery')) return;
  let view;
  let generation = 0;
  const syncTheme = bindPreferences((theme, rtl) => view?.player.preferences(theme, rtl));
  const chooseStory = async (button) => {
    const current = ++generation;
    const story = button.dataset.story;
    const sourceUrl = new URL(`./stories/${story}.fret`, import.meta.url);
    if (view) {
      const source = await readAsset(sourceUrl);
      if (current !== generation) return;
      const result = view.loadSource(source, false);
      if (result.diagnostics.length) throw new Error(result.diagnostics[0].message);
    }
    for (const peer of stories) peer.setAttribute('aria-pressed', String(peer === button));
    document.querySelector('#story-title').textContent = button.querySelector('strong').textContent;
    document.querySelector('#story-source').href = `./stories/${story}.fret`;
  };

  view = await PlayerView.load(params.get('demo') === 'story' ? 'story' : 'gallery');
  if (view) syncTheme();
  else {
    photo.hidden = false;
    status.textContent = 'Static registry preview';
    document.querySelector('#player-placeholder p').textContent = 'The live gallery requires a WASM build.';
  }
  for (const button of stories) button.addEventListener('click', () => chooseStory(button).catch((error) => showError(status, error)));
  await chooseStory(stories.find((button) => button.dataset.story === params.get('story')) ?? stories[0]);
}

main().catch((error) => {
  showError(status, error);
  photo.hidden = false;
  document.querySelector('#player-placeholder p').textContent = 'Showing the registry capture while the player is unavailable.';
});
