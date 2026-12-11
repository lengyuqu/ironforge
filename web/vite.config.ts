import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vite';

export default defineConfig({
	plugins: [
		sveltekit({
			compilerOptions: {
				runes: ({ filename }) =>
					filename.split(/[/\\]/).includes('node_modules') ? undefined : true
			},
			adapter: adapter({
				pages: 'build',
				assets: 'build',
				fallback: 'index.html',
				precompress: false,
				strict: true
			}),
			// Kit 3 removed the built-in `$lib` import. Keep the existing aliases.
			alias: {
				$lib: 'src/lib',
				$api: 'src/lib/api',
				$components: 'src/lib/components'
			}
		})
	],
	server: {
		proxy: {
			'/api/v1': 'http://127.0.0.1:8080',
			'/health': 'http://127.0.0.1:8080'
		}
	}
});
