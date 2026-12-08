// The Lore repositories a person can read, then what each holds, a page at a time. The server says
// what shows each folder, which folders are one object, and answers the pictures that are ready with
// the page. A location is { repository: { id, name }, folders: [names] }, and none is the list of
// repositories.
veoveoGallery((ui) => {
  // The native gallery installs ui.go after calling this adapter factory.
  veoveoViewer.moves((at) => ui.go(at));
  const branch = () => veoveoViewer.filesBranch();
  const viewUrl = (item) => {
    const parts = ["view", "lore", item.repository.id, item.branch, ...item.path.split("/")];
    return `/${parts.map((part, index) => index === 3 ? encodeURIComponent(part).replace(/^%40/, "@") : encodeURIComponent(part)).join("/")}`;
  };
  const keyOf = (repository, ref, path) => `${repository.id}\0${ref}\0${path}`;
  const refOf = (value, fallback) => value ? `@${value}` : fallback;
  const coverOf = (repository, ref, cover) =>
    cover.map((path) => ({ key: keyOf(repository, ref, path), repository, branch: ref, path }));
  const sourceOf = (item) => ({ repository: item.repository.id, branch: item.branch, path: item.path });

  const repositoryItem = (entry, ref) => {
    const repository = { id: entry.repository, name: entry.name };
    return {
      key: `repository\0${repository.id}`,
      name: repository.name,
      kind: "repository",
      about: "Repository",
      folder: true,
      repository,
      folders: [],
      branch: ref,
      cover: entry.cover && coverOf(repository, ref, entry.cover),
    };
  };
  const itemOf = (repository, ref, entry) => {
    const path = entry.stage || entry.path;
    const key = keyOf(repository, ref, path);
    if (entry.type === "link") {
      return { key, name: entry.name, kind: "link", about: "Linked repository", disabled: true };
    }
    const fields = { repository, branch: ref, path, type: entry.type, size: entry.size };
    if (entry.stage) {
      return {
        key,
        name: entry.name,
        kind: "scene",
        badge: "",
        about: ui.size(entry.size),
        fields,
        repository,
        branch: ref,
        path,
        into: { repository, folders: entry.path.split("/") },
      };
    }
    if (entry.type === "directory") {
      return {
        key,
        name: entry.name,
        kind: "folder",
        about: ui.size(entry.size) || "Folder",
        folder: true,
        repository,
        folders: entry.path.split("/"),
        branch: ref,
        cover: entry.cover && coverOf(repository, ref, entry.cover),
      };
    }
    return {
      key,
      name: entry.name,
      kind: ui.kindOf(entry.name),
      about: ui.size(entry.size),
      fields,
      repository,
      branch: ref,
      path,
    };
  };

  // While the server is drawing a repository's pictures ahead, an open page keeps it company, since
  // the drawing lasts only as long as someone's last request. A hidden page does not.
  let company = null;
  const keepCompany = (at, filling) => {
    clearTimeout(company);
    if (!at || !filling) return;
    company = setTimeout(async () => {
      if (document.visibilityState !== "visible") return keepCompany(at, true);
      const page = await ui.tool("browse", { repository: at.repository.id, branch: branch(), limit: 1 }).catch(() => ({ filling: true }));
      keepCompany(at, page.filling);
    }, 30000);
  };

  const trailOf = (at) => {
    const trail = [{ label: "Repositories", at: null }, { label: at.repository.name, at: { repository: at.repository, folders: [] } }];
    at.folders.forEach((folder, index) => {
      trail.push({ label: folder, at: { repository: at.repository, folders: at.folders.slice(0, index + 1) } });
    });
    return trail;
  };

  return {
    title: "Repo",
    placeholder: "Search",
    remoteSearch: true,
    refresh: true,
    list: async ({ at, search, cursor }) => {
      veoveoViewer.inRepository(at ? at.repository : null, at?.folders || []);
      const asked = {};
      const current = branch();
      if (at) {
        asked.repository = at.repository.id;
        asked.branch = current;
        asked.with_revision = true;
        if (at.folders.length) asked.path = at.folders.join("/");
      }
      if (search) asked.search = search;
      if (cursor) asked.cursor = cursor;
      const page = await ui.tool("browse", asked);
      keepCompany(at, page.filling);
      const ref = refOf(page.revision, current);
      return {
        items: at ? page.items.map((entry) => itemOf(at.repository, ref, entry))
          : page.items.map((entry) => repositoryItem(entry, ref)),
        next: page.next,
        trail: at ? trailOf(at) : [{ label: "Repositories" }],
        empty: at ? "Nothing here." : "You can read no repositories yet.",
        pictures: page.pictures.map((picture) => ({
          key: keyOf({ id: picture.repository }, ref, picture.path),
          mediaType: picture.mediaType,
          data: picture.data,
        })),
      };
    },
    enter: (item) => ({ repository: item.repository, folders: item.folders }),
    covers: async (items) => {
      const groups = new Map();
      items.forEach((item, index) => {
        if (!groups.has(item.branch)) groups.set(item.branch, []);
        groups.get(item.branch).push({ item, index });
      });
      const results = [];
      await Promise.all([...groups].map(async ([ref, group]) => {
        const { covers } = await ui.tool("covers", {
          branch: ref,
          folders: group.map(({ item }) => (item.folders.length
            ? { repository: item.repository.id, path: item.folders.join("/") }
            : { repository: item.repository.id })),
        });
        group.forEach(({ item, index }, offset) => {
          results[index] = coverOf(item.repository, ref, covers[offset]?.files || []);
        });
      }));
      return results;
    },
    thumbnails: async (items, size) => (await ui.tool("thumbnails", {
      files: items.map(sourceOf),
      size,
    }, ui.PICTURE_TIMEOUT)).thumbnails,
    thumbnail: (item, size) => ui.tool("thumbnail", { ...sourceOf(item), size }, ui.PICTURE_TIMEOUT),
    open: viewUrl,
    openLabel: (item) => /\.(usd|usda|usdc|usdz)$/i.test(item.path) ? "Open in USD viewer" : "Open file",
    location: {
      encode: (item) => ({ previewRepository: item.repository.id, previewRef: item.branch, previewPath: item.path }),
      key: (args) => {
        const source = veoveoViewer.previewSource(args);
        return source && keyOf({ id: source.repository }, source.branch, source.path);
      },
      resolve: async (args) => {
        const source = veoveoViewer.previewSource(args);
        if (!source) return null;
        const { items, repositoryName } = await ui.tool("browse", {
          repository: source.repository, branch: source.branch, file: source.path, with_revision: true,
        });
        if (!items.length) return null;
        const repository = { id: source.repository, name: repositoryName || source.repository };
        return itemOf(repository, source.branch, items[0]);
      },
    },
  };
});
