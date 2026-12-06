function mark() {}

const oneLine = () => mark();

const multiLine = (
) => {
  mark();
};

export class Holder {
  run = () => mark();
  #priv = () => mark();
}

function* genStar() {
  mark();
}

export default function () {
  mark();
}

export default class {
  method() {
    mark();
  }
}