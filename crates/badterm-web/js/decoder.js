// Decodes the sounds a BBS sends (Opus, Vorbis, FLAC, MP3) away from the
// worker that draws, so a song arriving never costs a frame.

import { Machine } from './machine.js';

let machine;

onmessage = async ({ data }) => {
  if (data.module) {
    machine = Machine.start(data.module);
    return;
  }
  let pcm;
  try {
    pcm = (await machine).decode(data.data);
  } catch (e) {
    console.warn(`badterm: decoding a sound: ${e}`);
    pcm = new Int16Array(0);
  }
  postMessage({ id: data.id, pcm }, [pcm.buffer]);
};
