// The last step of the sound: an AudioWorklet that plays what worker.js
// mixes, a little ahead, and tells it how much has been played.

class Speaker extends AudioWorkletProcessor {
  constructor() {
    super();
    this.queue = [];
    this.at = 0; // samples into queue[0]
    this.played = 0;
    this.port.onmessage = ({ data }) => {
      this.mixer = data.port;
      this.mixer.onmessage = ({ data }) => {
        if (data) return this.queue.push(data);
        this.queue = [];
        this.at = 0;
      };
    };
  }

  process(_, [out]) {
    const left = out[0];
    const right = out[1] ?? out[0];
    let i = 0;
    while (i < left.length && this.queue.length) {
      const chunk = this.queue[0];
      const n = Math.min(left.length - i, (chunk.length - this.at) >> 1);
      for (let k = 0; k < n; k++, i++, this.at += 2) {
        left[i] = chunk[this.at];
        right[i] = chunk[this.at + 1];
      }
      if (this.at >= chunk.length) {
        this.queue.shift();
        this.at = 0;
      }
    }
    this.played += i;
    // Every few milliseconds, and at once when it has run dry.
    if (this.played >= 384 || (this.played && !this.queue.length)) {
      this.mixer?.postMessage(this.played);
      this.played = 0;
    }
    return true;
  }
}

registerProcessor('badterm-speaker', Speaker);
