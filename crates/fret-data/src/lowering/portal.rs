use super::*;

impl Lower {
    pub(super) fn portal_directive(
        &self,
        node: &SyntaxNode,
        payload: &SyntaxNode,
        key: &str,
        entries: &mut Vec<Entry>,
    ) -> Parsed<()> {
        let owner = need(node.parent(), self.at(node), "missing portal owner")?;
        let tag = compact(&self.get(owner, K::Name)?);
        self.at(node).ensure(
            !self.templates.contains(tag.as_str()),
            "portal directives require a retained node",
        )?;
        if key == "portal-host" {
            self.at(node).ensure(
                child(owner, K::Ref).is_some(),
                "a portal host requires a node handle",
            )?;
            for field in children(payload, K::DirectiveField) {
                let name = self.field_name(&field)?;
                let value = self.field_token(&field)?;
                entries.push(self.literal(
                    &field,
                    Some(&format!("@portal-host-{name}")),
                    value.text(),
                ));
            }
            return Ok(());
        }
        let field = self.get(payload, K::DirectiveField)?;
        let reference = self.get(&field, K::Ref)?;
        let target = self.ident(&reference, 0)?;
        entries.push(self.literal(&reference, Some("@portal-target"), target));
        if children(owner, K::DirectiveAttachment)
            .any(|directive| directive_key(&directive).as_deref() == Some("anchor-to"))
        {
            entries.push(self.literal(node, Some("@portal-opener"), true));
        }
        Ok(())
    }
}
