//! Branches held in memory, read as a host reads them.

use std::collections::BTreeMap;

use async_trait::async_trait;
use dialog_corpus::Changes;
use dialog_notation::live::Reader;
use dialog_peer::helpers::{test_repo, test_session_with_peer};
use dialog_repository::{Stack, StackEnv};
use tonk_document::Document;
use tonk_document::drawing::Shown;
use tonk_document::names::Concept;
use tonk_render::{Drawn, Host, RenderError, first, named, told};

/// A branch for each place, the page's own under none.
pub struct Held<E> {
    places: BTreeMap<Option<String>, Stack>,
    env: E,
}

/// The branches `places`, each holding its document, and those of a place that
/// is there again after it.
pub async fn holding(places: &[(Option<&str>, &str)]) -> Held<impl Reader + StackEnv> {
    let (env, peer) = test_session_with_peer().await;
    let repo = test_repo(&env, &peer).await;
    let mut held = BTreeMap::new();
    for (at, (place, text)) in places.iter().enumerate() {
        let place = place.map(String::from);
        if let Some(stack) = held.get(&place) {
            run(stack, text, &env).await;
            continue;
        }
        let branch = repo.branch(format!("place-{at}")).open();
        let branch = branch.perform(&env).await.expect("the branch opens");
        let stack = branch.stack().perform(&env).await;
        let stack = stack.expect("the stack opens");
        run(&stack, text, &env).await;
        held.insert(place, stack);
    }
    Held { places: held, env }
}

async fn run<E: Reader + StackEnv>(stack: &Stack, text: &str, env: &E) {
    let document = Document::check(stack, text, env).await;
    let document = document.expect("the document is sound");
    let landed = document
        .commit(stack, Changes::new(), |_, _| false, env)
        .await;
    landed.expect("the document lands");
}

impl<E: Reader + StackEnv> Held<E> {
    pub fn primary(&self) -> &Stack {
        self.stack(None).unwrap()
    }
    pub async fn visit(&self, path: &str) -> Result<tonk_render::Visit<'_, Self, E>, RenderError> {
        tonk_render::Visit::new(self, self.primary(), &self.env, path).await
    }
    fn stack(&self, place: Option<&str>) -> Result<&Stack, RenderError> {
        let stack = self.places.get(&place.map(String::from));
        stack.ok_or_else(|| RenderError::Elsewhere(place.unwrap_or("the page").into()))
    }
}

#[async_trait(?Send)]
impl<E: Reader + StackEnv> Host for Held<E> {
    async fn draw(&self, place: Option<&str>, shown: &Shown) -> Result<Drawn, RenderError> {
        first(self.stack(place)?, shown, &self.env).await
    }

    async fn concepts(
        &self,
        place: Option<&str>,
    ) -> Result<BTreeMap<String, Vec<Concept>>, RenderError> {
        named(self.stack(place)?, &self.env).await
    }

    async fn rows(&self, place: Option<&str>, question: &str) -> Result<Vec<String>, RenderError> {
        told(self.stack(place)?, question, &self.env).await
    }
}
