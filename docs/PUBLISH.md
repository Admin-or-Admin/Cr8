# Publishing Cr8

The Jekyll site is in `docs`. Its project path is `/Cr8`. The design gallery and this file are excluded from the generated site.

## GitHub Pages

1. After the website changes have been reviewed and pushed to `dev`, open the repository's **Settings → Pages**.
2. Choose **Deploy from a branch**, select **dev** and **/docs**, and save.
3. Check the Pages build in Actions. Open the published site and follow the Install link and a Guide section link.

The expected project URL is https://admin-or-admin.github.io/Cr8/. If publishing from a different branch, select the branch containing these files. If using a custom domain at the site root, set `baseurl` in `_config.yml` to an empty string.

## Local preview

With Jekyll and the Kramdown GFM parser installed, run this from the repository root.

```sh
jekyll serve --source docs --destination docs/_site
```

Open http://localhost:4000/Cr8/. Keep generated output out of source control. The homepage, shared layout and Markdown require Jekyll rendering.
