/**
 * A code block marked `live` becomes an editor with the engine behind it.
 *
 * It stays a code block for everybody who reads the Markdown. The requests to
 * try are in the `http` block that follows.
 */
export function remarkLive() {
  return (tree) => {
    const walk = (parent) => {
      const kept = [];
      const children = parent.children;
      for (let at = 0; at < children.length; at++) {
        const node = children[at];
        // In Markdown a component is HTML that nobody knows.
        const own = /^<(FileMaker) \/>$/.exec(node.value ?? '');
        if (node.type === 'html' && own) {
          kept.push({
            type: 'mdxJsxFlowElement',
            name: own[1],
            attributes: [],
            children: [],
          });
          continue;
        }
        const isLive =
          node.type === 'code' && /(^|\s)live(\s|$)/.test(node.meta ?? '');
        if (!isLive) {
          if (node.children) walk(node);
          kept.push(node);
          continue;
        }
        const props = { source: node.value, lang: node.lang };
        const after = children[at + 1];
        if (after?.type === 'code' && after.lang === 'http') {
          props.requests = after.value;
          at++;
        }
        kept.push({
          type: 'mdxJsxFlowElement',
          name: 'Live',
          attributes: Object.entries(props).map(([name, value]) => ({
            type: 'mdxJsxAttribute',
            name,
            value,
          })),
          children: [],
        });
      }
      parent.children = kept;
    };
    walk(tree);
  };
}
