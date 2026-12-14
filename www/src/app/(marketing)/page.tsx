import Image from "next/image";

const DOWNLOADS = "https://download.luma.show";
const SOURCE = "https://github.com/lumashow/luma";

export default function LandingPage() {
	return (
		<main className="hero">
			<div className="sky" aria-hidden="true" />

			<header className="bar">
				<span className="wordmark">Luma</span>
				<nav>
					<a href={SOURCE}>GitHub</a>
				</nav>
			</header>

			<div className="pitch">
				<h1>Lights that know the song.</h1>
				<p>
					Luma listens to your music and builds the light show with you. No
					lighting experience needed. Say what you want and watch it happen.
				</p>
				<div className="actions">
					<a className="download" href={`${DOWNLOADS}/stable/Luma-aarch64.dmg`}>
						Download for Mac
					</a>
					<a
						className="quiet"
						href={`${DOWNLOADS}/stable/luma-windows-x86_64.zip`}
					>
						Windows
					</a>
				</div>
				<span className="fineprint">
					Free and open source. The Mac build needs Apple silicon. On Linux:{" "}
					<code>curl -fsSL {DOWNLOADS}/install.sh | sh</code>
				</span>
			</div>

			<div className="window">
				<Image
					src="/screenshots/arrange.webp"
					alt="Luma in Arrange: the agent's notes on the show it wrote at the left, the stage lit in red under two white beams, and the score's clips in lanes under the song's waveform."
					width={2000}
					height={1248}
					priority
					sizes="(min-width: 2000px) 60vw, (min-width: 1296px) 1200px, 100vw"
				/>
			</div>
		</main>
	);
}
